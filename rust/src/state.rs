//! What the client knows: users and their presence, channels, private chats, friends, unread counts.
//!
//! Fed one protocol Message at a time from the GUI thread (single-threaded, no locks needed).
//! `apply` returns the names of the views that changed so the GUI redraws only those.
//! Port of `barchat/state.py`.

use crate::protocol::{kv, Message, Status};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Default)]
pub struct User {
    pub name: String,
    pub country: String,
    pub user_id: String,
    pub lobby_client: String,
    pub status: Status,
    /// battle room id the user sits in, if any
    pub battle: Option<String>,
    /// the server has sent this user's status (it sends it only to the lobbies it lists, see
    /// client::STATUS_CLIENT_NAME); until then online/away/playing is not known
    pub status_known: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Say,
    Ex,
    Sys,
}

#[derive(Debug, Clone)]
pub struct Line {
    /// seconds since the Unix epoch
    pub ts: u64,
    /// sender name, or "" for a system line
    pub who: String,
    pub text: String,
    pub kind: Kind,
}

impl Line {
    pub fn new(who: &str, text: &str, kind: Kind) -> Line {
        let ts = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        Line { ts, who: who.to_string(), text: text.to_string(), kind }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Channel {
    pub name: String,
    pub members: BTreeSet<String>,
    pub topic: String,
    pub lines: Vec<Line>,
}

/// Per conversation, oldest dropped: memory stays bounded however long it runs.
pub const MAX_LINES: usize = 2000;

fn push(lines: &mut Vec<Line>, line: Line) {
    lines.push(line);
    if lines.len() > MAX_LINES {
        let extra = lines.len() - MAX_LINES;
        lines.drain(..extra);
    }
}

pub type Changed = HashSet<String>;

fn ch(items: &[&str]) -> Changed {
    items.iter().map(|s| s.to_string()).collect()
}

#[derive(Debug, Default)]
pub struct ChatState {
    pub me: Option<String>,
    pub logged_in: bool,
    /// LOGININFOEND seen
    pub login_done: bool,
    pub denied: Option<String>,
    pub queued: bool,
    pub agreement: Vec<String>,
    pub users: HashMap<String, User>,
    /// joined channels
    pub channels: BTreeMap<String, Channel>,
    /// from CHANNELS: name -> member count
    pub channel_list: BTreeMap<String, i64>,
    channel_list_new: Option<BTreeMap<String, i64>>,
    /// channels to rejoin after a reconnect
    pub wanted: Vec<String>,
    pub pms: BTreeMap<String, Vec<Line>>,
    pub friends: BTreeSet<String>,
    friends_new: Option<BTreeSet<String>>,
    pub requests: BTreeSet<String>,
    requests_new: Option<BTreeSet<String>>,
    /// "#chan" / "@user" -> count
    pub unread: HashMap<String, u32>,
    /// the conversation on screen
    pub active: Option<String>,
    /// MOTD, SERVERMSG, errors
    pub server: Vec<Line>,
    /// our own away flag, sent with MYSTATUS and re-sent after a reconnect
    pub my_away: bool,
    /// private messages and mentions of our name not yet shown as a notification (the GUI drains it)
    pub alerts: Vec<Alert>,
    /// a friend's presence changed after login: (name, what happened, e.g. "started playing"); the GUI drains it
    pub status_events: Vec<(String, String)>,
    /// where chat history is kept (the account's folder is added after login); None keeps none
    pub history_root: Option<std::path::PathBuf>,
    /// friends' status changes are written into the chat (Options; on by default, set by the GUI)
    pub status_lines: bool,
}

/// What a change of presence says, as a line: "logged in", "joined a battle room", "started playing"...
pub fn presence_change(before: &str, after: &str) -> String {
    match (before, after) {
        (_, "offline") => "went offline".into(),
        ("offline", "online" | "logged in") => "logged in".into(),
        ("offline", a) => format!("logged in ({a})"),
        (_, "playing") => "started playing".into(),
        ("playing", "in battle room") => "finished playing (back in the battle room)".into(),
        ("playing", _) => "finished playing".into(),
        (_, "in battle room") => "joined a battle room".into(),
        ("in battle room", "away") => "left the battle room (away)".into(),
        ("in battle room", _) => "left the battle room".into(),
        (_, "away") => "is away".into(),
        ("away", _) => "is back".into(),
        (_, a) => format!("is {a}"),
    }
}

/// Something worth a notification: a private message, or our name said in a channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alert {
    /// the conversation: "@user", "#channel", or "server" (a friend request)
    pub key: String,
    pub title: String,
    pub body: String,
}

/// True when `name` appears in `text` as a whole word, case ignored ("hi Alice!" mentions alice,
/// "malice" does not).
pub fn mentions(text: &str, name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let t = text.to_lowercase();
    let n = name.to_lowercase();
    let word = |c: char| c.is_alphanumeric() || c == '_' || c == '[' || c == ']';
    let mut start = 0;
    while let Some(i) = t[start..].find(&n) {
        let a = start + i;
        let b = a + n.len();
        let before_ok = t[..a].chars().next_back().is_none_or(|c| !word(c));
        let after_ok = t[b..].chars().next().is_none_or(|c| !word(c));
        if before_ok && after_ok {
            return true;
        }
        start = a + t[a..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

impl ChatState {
    pub fn new() -> ChatState {
        ChatState::default()
    }

    // ------------------------------------------------------------ helpers
    pub fn sys(&mut self, text: &str) {
        push(&mut self.server, Line::new("", text, Kind::Sys));
    }

    /// A system line in one conversation ("#channel", "@user", or the server tab); never saved.
    pub fn note(&mut self, key: &str, text: &str) {
        let line = Line::new("", text, Kind::Sys);
        if let Some(c) = key.strip_prefix('#').and_then(|n| self.channels.get_mut(n)) {
            push(&mut c.lines, line);
        } else if let Some(u) = key.strip_prefix('@') {
            push(self.pm_lines(u), line);
        } else {
            push(&mut self.server, line);
        }
    }

    /// offline | logged in (status not sent) | online | away | in battle room | playing (in a running game).
    pub fn presence(&self, name: &str) -> &'static str {
        match self.users.get(name) {
            None => "offline",
            Some(u) if u.status.in_game => "playing",
            Some(u) if u.battle.is_some() => "in battle room",
            Some(u) if !u.status_known => "logged in",
            Some(u) if u.status.away => "away",
            Some(_) => "online",
        }
    }

    /// With "Show only online players" on, a contact is left out of the lists while offline, unless a private
    /// chat with them is open in view or has unread messages (those are never hidden).
    pub fn hidden_offline(&self, name: &str) -> bool {
        let key = format!("@{name}");
        self.presence(name) == "offline" && !self.unread.contains_key(&key) && self.active.as_deref() != Some(key.as_str())
    }

    pub fn set_active(&mut self, key: Option<&str>) {
        self.active = key.map(str::to_string);
        if let Some(k) = key {
            self.unread.remove(k);
        }
    }

    fn bump(&mut self, key: &str) {
        if self.active.as_deref() != Some(key) {
            *self.unread.entry(key.to_string()).or_insert(0) += 1;
        }
    }

    /// Everything the server told us about who is online is void until it tells us again.
    pub fn connection_lost(&mut self) {
        self.logged_in = false;
        self.login_done = false;
        self.queued = false;
        self.users.clear();
        for c in self.channels.values_mut() {
            c.members.clear();
            push(&mut c.lines, Line::new("", "connection lost, will rejoin", Kind::Sys));
        }
        // channels stay (with their history) and are rejoined from `wanted` after the next login
    }

    /// This account's history folder, once logged in.
    fn history_dir(&self) -> Option<std::path::PathBuf> {
        Some(self.history_root.as_ref()?.join(self.me.as_deref()?))
    }

    /// The saved lines of a conversation opened for the first time this run, with a marker after them.
    fn history(&self, key: &str) -> Vec<Line> {
        let Some(dir) = self.history_dir() else { return Vec::new() };
        let mut lines = crate::history::load(&dir, key);
        if !lines.is_empty() {
            lines.push(Line::new("", "earlier messages above", Kind::Sys));
        }
        lines
    }

    fn record(&self, key: &str, line: &Line) {
        if let Some(dir) = self.history_dir() {
            let _ = crate::history::append(&dir, key, line);
        }
    }

    /// The server named flooding: say why it happens and what to change.
    pub fn flood_note(&mut self, text: &str) {
        if text.to_lowercase().contains("flood") {
            self.sys(
                "flood protection: the server got more commands than it allows (200 a minute). barchat queues what you                  send below its limit; lower Options > Flood protection, and check no other barchat or BAR lobby is                  logged in to the same account (each login drops the other, and the reconnects add up)",
            );
        }
    }

    pub fn pm_lines(&mut self, user: &str) -> &mut Vec<Line> {
        if !self.pms.contains_key(user) {
            let past = self.history(&format!("@{user}"));
            self.pms.insert(user.to_string(), past);
        }
        self.pms.get_mut(user).expect("inserted above")
    }

    /// A private line: kept on disk and shown.
    fn pm_said(&mut self, user: &str, line: Line) {
        self.pm_lines(user); // the history is read before this line joins it
        self.record(&format!("@{user}"), &line);
        push(self.pm_lines(user), line);
    }

    // ------------------------------------------------------------ the protocol
    /// Apply one server message; a friend's presence that changed by it (once the login's own burst of
    /// ADDUSER/CLIENTSTATUS is over) is reported in the server tab and their private chat, and queued for the GUI.
    pub fn apply(&mut self, m: &Message) -> Changed {
        let who = match m.cmd.as_str() {
            "ADDUSER" | "REMOVEUSER" | "CLIENTSTATUS" => m.args.split(' ').next(),
            "JOINEDBATTLE" | "LEFTBATTLE" => m.args.split(' ').nth(1),
            _ => None,
        }
        .map(|n| n.trim().to_string())
        .filter(|n| self.login_done && self.friends.contains(n));
        let before = who.as_deref().map(|n| self.presence(n));
        let changed = self.apply_inner(m);
        if let (Some(n), Some(b)) = (who, before) {
            let after = self.presence(&n);
            // a status arriving after the login line ("logged in" -> online) is no news
            if after != b && !(b == "logged in" && after == "online") {
                let what = presence_change(b, after);
                if self.status_lines {
                    self.sys(&format!("{n} {what}"));
                    if let Some(lines) = self.pms.get_mut(&n) {
                        push(lines, Line::new("", &format!("{n} {what}"), Kind::Sys));
                    }
                }
                self.status_events.push((n, what));
            }
        }
        changed
    }

    fn apply_inner(&mut self, m: &Message) -> Changed {
        let a = m.args.as_str();
        match m.cmd.as_str() {
            "TASSERVER" => {
                self.sys(&format!("connected ({a})"));
                ch(&["server"])
            }
            "ACCEPTED" => {
                let me = a.trim().to_string();
                self.sys(&format!("logged in as {me}"));
                self.me = Some(me);
                self.logged_in = true;
                self.denied = None;
                self.queued = false;
                ch(&["server", "login"])
            }
            "DENIED" => {
                let d = if a.is_empty() { "login denied".to_string() } else { a.to_string() };
                self.sys(&format!("login denied: {d}"));
                self.denied = Some(d);
                ch(&["server", "login"])
            }
            "QUEUED" => {
                self.queued = true;
                self.sys("login queued by the server, waiting...");
                ch(&["server", "login"])
            }
            "AGREEMENT" => {
                self.agreement.push(a.to_string());
                Changed::new()
            }
            "AGREEMENTEND" => {
                let d = "account not verified: accept the user agreement and verify the account \
                         in the official BAR client or website first";
                self.sys(d);
                self.denied = Some(d.to_string());
                ch(&["server", "login"])
            }
            "MOTD" | "SERVERMSG" => {
                self.sys(a);
                self.flood_note(a);
                ch(&["server"])
            }
            "s.system.disconnect" => {
                self.sys(&format!("server disconnected us: {a}"));
                if a.trim() == "Logged out" {
                    self.sys(
                        "this account logged in somewhere else (the BAR lobby, or another barchat): the server                          allows one login per account, so barchat stays out (if BAR is running it logs in again                          once BAR closes)",
                    );
                }
                self.flood_note(a);
                ch(&["server"])
            }
            "s.system.shutdown" => {
                self.sys("server is shutting down");
                ch(&["server"])
            }
            "NO" => {
                self.sys(&format!("server refused: {a}"));
                ch(&["server"])
            }
            "ADDUSER" => {
                let p = m.split(4);
                let u = self.users.entry(p[0].clone()).or_insert_with(|| User { name: p[0].clone(), ..User::default() });
                u.country = p[1].clone();
                u.user_id = p[2].clone();
                u.lobby_client = p[3].clone();
                ch(&["users"])
            }
            "REMOVEUSER" => {
                let name = a.split(' ').next().unwrap_or("");
                self.users.remove(name);
                ch(&["users"])
            }
            "CLIENTSTATUS" => {
                let p = m.split(2);
                let Some(status) = Status::parse(&p[1]) else { return Changed::new() };
                let u = self.users.entry(p[0].clone()).or_insert_with(|| User { name: p[0].clone(), ..User::default() });
                u.status = status;
                u.status_known = true;
                ch(&["users"])
            }
            "JOINEDBATTLE" => {
                let p = m.split(3);
                match self.users.get_mut(&p[1]) {
                    Some(u) => {
                        u.battle = Some(p[0].clone());
                        ch(&["users"])
                    }
                    None => Changed::new(),
                }
            }
            "LEFTBATTLE" => {
                let p = m.split(2);
                match self.users.get_mut(p[1].trim()) {
                    Some(u) if u.battle.as_deref() == Some(p[0].as_str()) => {
                        u.battle = None;
                        ch(&["users"])
                    }
                    _ => Changed::new(),
                }
            }
            "LOGININFOEND" => {
                self.login_done = true;
                ch(&["login", "users"])
            }
            // channels
            "CHANNELS" => {
                self.channel_list_new = Some(BTreeMap::new());
                Changed::new()
            }
            "CHANNEL" => {
                let p = m.split(3);
                let count = p[1].parse().unwrap_or(0);
                let target = self.channel_list_new.as_mut().unwrap_or(&mut self.channel_list);
                target.insert(p[0].clone(), count);
                Changed::new()
            }
            "ENDOFCHANNELS" => {
                if let Some(new) = self.channel_list_new.take() {
                    self.channel_list = new;
                }
                ch(&["channels"])
            }
            "JOIN" => {
                let name = a.trim().to_string();
                if !self.channels.contains_key(&name) {
                    let lines = self.history(&format!("#{name}"));
                    self.channels.insert(name.clone(), Channel { name: name.clone(), lines, ..Channel::default() });
                }
                let c = self.channels.get_mut(&name).expect("inserted above");
                push(&mut c.lines, Line::new("", &format!("joined #{name}"), Kind::Sys));
                if !self.wanted.contains(&name) {
                    self.wanted.push(name.clone());
                }
                ch(&["joined", &format!("chan:{name}")])
            }
            "JOINFAILED" => {
                let (name, reason) = a.split_once('\t').unwrap_or((a, ""));
                self.wanted.retain(|w| w != name);
                self.sys(&format!("could not join #{name}: {reason}"));
                ch(&["server", "joined"])
            }
            "JOINED" => {
                let p = m.split(2);
                match self.channels.get_mut(&p[0]) {
                    Some(c) => {
                        c.members.insert(p[1].clone());
                        ch(&[&format!("chan:{}", p[0]), &format!("members:{}", p[0])])
                    }
                    None => Changed::new(),
                }
            }
            "LEFT" => {
                let p = m.split(3);
                if self.me.as_deref() == Some(p[1].as_str()) {
                    self.channels.remove(&p[0]);
                    return ch(&["joined"]);
                }
                match self.channels.get_mut(&p[0]) {
                    Some(c) => {
                        c.members.remove(&p[1]);
                        ch(&[&format!("members:{}", p[0])])
                    }
                    None => Changed::new(),
                }
            }
            "CLIENTS" => {
                let (name, members) = a.split_once(' ').unwrap_or((a, ""));
                match self.channels.get_mut(name) {
                    Some(c) => {
                        c.members.extend(members.split(' ').filter(|x| !x.is_empty()).map(str::to_string));
                        ch(&[&format!("members:{name}")])
                    }
                    None => Changed::new(),
                }
            }
            "CHANNELTOPIC" => {
                let (name, rest) = a.split_once(' ').unwrap_or((a, ""));
                match self.channels.get_mut(name) {
                    Some(c) => {
                        c.topic = rest.to_string();
                        ch(&[&format!("chan:{name}")])
                    }
                    None => Changed::new(),
                }
            }
            "SAID" => self.said(m, Kind::Say),
            "SAIDEX" => self.said(m, Kind::Ex),
            // private messages
            "SAYPRIVATE" => {
                // The server echoes what we sent (spring_in.ex SAYPRIVATE -> reply :sent_direct_message)
                let p = m.split(2);
                let me = self.me.clone().unwrap_or_else(|| "me".to_string());
                self.pm_said(&p[0], Line::new(&me, &p[1], Kind::Say));
                ch(&[&format!("pm:{}", p[0]), "pms"])
            }
            "SAIDPRIVATE" => {
                let p = m.split(2);
                self.pm_said(&p[0], Line::new(&p[0], &p[1], Kind::Say));
                self.bump(&format!("@{}", p[0]));
                self.alerts.push(Alert { key: format!("@{}", p[0]), title: format!("{} (private)", p[0]), body: p[1].clone() });
                ch(&[&format!("pm:{}", p[0]), "pms", "unread"])
            }
            // friends: the server re-sends the whole list whenever it changes (spring_tcp_server user_updated)
            "FRIENDLISTBEGIN" => {
                self.friends_new = Some(BTreeSet::new());
                Changed::new()
            }
            "FRIENDLIST" => {
                if let Some(name) = kv(a).remove("userName") {
                    self.friends_new.as_mut().unwrap_or(&mut self.friends).insert(name);
                }
                Changed::new()
            }
            "FRIENDLISTEND" => {
                if let Some(new) = self.friends_new.take() {
                    self.friends = new;
                }
                ch(&["users"])
            }
            "FRIENDREQUESTLISTBEGIN" => {
                self.requests_new = Some(BTreeSet::new());
                Changed::new()
            }
            "FRIENDREQUESTLIST" => {
                if let Some(name) = kv(a).remove("userName") {
                    self.requests_new.as_mut().unwrap_or(&mut self.requests).insert(name);
                }
                Changed::new()
            }
            "FRIENDREQUESTLISTEND" => {
                if let Some(new) = self.requests_new.take() {
                    let fresh: Vec<String> = new.difference(&self.requests).cloned().collect();
                    self.requests = new;
                    for n in fresh {
                        self.sys(&format!("friend request from {n}"));
                        if self.login_done {
                            // the login's own list is not news
                            self.alerts.push(Alert { key: "server".into(), title: "Friend request".into(), body: format!("{n} wants to be your friend") });
                        }
                    }
                }
                ch(&["users", "requests", "server"])
            }
            _ => Changed::new(),
        }
    }

    fn said(&mut self, m: &Message, kind: Kind) -> Changed {
        let p = m.split(3);
        if !self.channels.contains_key(&p[0]) {
            return Changed::new();
        }
        let line = Line::new(&p[1], &p[2], kind);
        self.record(&format!("#{}", p[0]), &line);
        let c = self.channels.get_mut(&p[0]).expect("checked above");
        push(&mut c.lines, line);
        if self.me.as_deref() != Some(p[1].as_str()) {
            self.bump(&format!("#{}", p[0]));
            if self.me.as_deref().is_some_and(|me| mentions(&p[2], me)) {
                let body = if kind == Kind::Ex { format!("* {} {}", p[1], p[2]) } else { p[2].clone() };
                self.alerts.push(Alert { key: format!("#{}", p[0]), title: format!("{} in #{}", p[1], p[0]), body });
            }
        }
        ch(&[&format!("chan:{}", p[0]), "unread"])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::parse_line;

    #[test]
    fn friend_status_changes_are_reported() {
        let mut st = ChatState::new();
        st.status_lines = true;
        // the login's own burst says nothing
        feed(&mut st, &["ACCEPTED alice", "FRIENDLISTBEGIN", "FRIENDLIST userName=bob", "FRIENDLISTEND",
            "ADDUSER bob XX 101 barchat", "CLIENTSTATUS bob 0", "ADDUSER carol XX 102 barchat", "LOGININFOEND"]);
        assert!(st.status_events.is_empty());
        feed(&mut st, &["JOINEDBATTLE 7 bob x", "CLIENTSTATUS bob 1", "CLIENTSTATUS bob 0", "LEFTBATTLE 7 bob",
            "REMOVEUSER bob", "ADDUSER bob XX 101 barchat", "CLIENTSTATUS carol 1"]);
        let got: Vec<&str> = st.status_events.iter().map(|e| e.1.as_str()).collect();
        assert_eq!(got, ["joined a battle room", "started playing", "finished playing (back in the battle room)",
            "left the battle room", "went offline", "logged in"]);
        // carol is not a friend: nothing
        assert!(st.status_events.iter().all(|e| e.0 == "bob"));
    }

    #[test]
    fn offline_contacts_hide_unless_unread_or_in_view() {
        let mut st = ChatState::new();
        feed(&mut st, &["ACCEPTED alice", "FRIENDLISTBEGIN", "FRIENDLIST userName=bob", "FRIENDLIST userName=carol",
            "FRIENDLIST userName=dave", "FRIENDLISTEND", "ADDUSER bob XX 101 barchat", "LOGININFOEND"]);
        assert!(!st.hidden_offline("bob"));
        assert!(st.hidden_offline("carol"));
        st.unread.insert("@dave".into(), 1);
        assert!(!st.hidden_offline("dave"));
        st.set_active(Some("@carol"));
        assert!(!st.hidden_offline("carol"));
    }

    #[test]
    fn a_new_friend_request_alerts_but_the_login_list_does_not() {
        let mut st = ChatState::new();
        feed(&mut st, &["ACCEPTED alice", "FRIENDREQUESTLISTBEGIN", "FRIENDREQUESTLIST userName=bob", "FRIENDREQUESTLISTEND", "LOGININFOEND"]);
        assert!(st.alerts.is_empty());
        feed(&mut st, &["FRIENDREQUESTLISTBEGIN", "FRIENDREQUESTLIST userName=bob", "FRIENDREQUESTLIST userName=carol", "FRIENDREQUESTLISTEND"]);
        assert_eq!(st.alerts.len(), 1);
        assert_eq!((st.alerts[0].key.as_str(), st.alerts[0].body.as_str()), ("server", "carol wants to be your friend"));
    }

    #[test]
    fn history_survives_a_restart() {
        let root = std::env::temp_dir().join(format!("barchat-hist-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut st = ChatState::new();
        st.history_root = Some(root.clone());
        feed(&mut st, &["ACCEPTED alice", "JOIN main", "SAID main bob hello there", "SAIDEX main bob waves",
            "SAIDPRIVATE bob psst", "SAYPRIVATE bob hi"]);
        let mut again = ChatState::new();
        again.history_root = Some(root.clone());
        feed(&mut again, &["ACCEPTED alice", "JOIN main", "SAIDPRIVATE bob back"]);
        let chan: Vec<&str> = again.channels["main"].lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(chan, ["hello there", "waves", "earlier messages above", "joined #main"]);
        let pm: Vec<&str> = again.pms["bob"].iter().map(|l| l.text.as_str()).collect();
        assert_eq!(pm, ["psst", "hi", "earlier messages above", "back"]);
        // another account sees none of it
        let mut other = ChatState::new();
        other.history_root = Some(root.clone());
        feed(&mut other, &["ACCEPTED carol", "JOIN main"]);
        assert_eq!(other.channels["main"].lines.len(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    fn feed(st: &mut ChatState, lines: &[&str]) {
        for l in lines {
            st.apply(&parse_line(l).unwrap());
        }
    }

    #[test]
    fn presence_unread_and_lists() {
        let mut st = ChatState::new();
        feed(&mut st, &["ACCEPTED alice", "ADDUSER bob XX 101 barchat 0.1", "CLIENTSTATUS bob 1", "LOGININFOEND"]);
        assert_eq!(st.presence("bob"), "playing");
        assert_eq!(st.presence("carol"), "offline");
        feed(&mut st, &["CLIENTSTATUS bob 2"]);
        assert_eq!(st.presence("bob"), "away");
        feed(&mut st, &["JOINEDBATTLE 7 bob x", "CLIENTSTATUS bob 0"]);
        assert_eq!(st.presence("bob"), "in battle room");
        feed(&mut st, &["LEFTBATTLE 7 bob"]);
        assert_eq!(st.presence("bob"), "online");
        feed(&mut st, &["JOIN main", "CLIENTS main alice bob", "SAID main bob hi there", "SAID main alice mine"]);
        assert_eq!(st.unread.get("#main"), Some(&1));
        assert_eq!(st.channels["main"].members.len(), 2);
        st.set_active(Some("#main"));
        assert!(!st.unread.contains_key("#main"));
        feed(&mut st, &["FRIENDLISTBEGIN", "FRIENDLIST userName=bob", "FRIENDLISTEND"]);
        assert!(st.friends.contains("bob"));
        feed(&mut st, &["FRIENDREQUESTLISTBEGIN", "FRIENDREQUESTLIST userName=carol", "FRIENDREQUESTLISTEND"]);
        assert!(st.server.iter().any(|l| l.text == "friend request from carol"));
        feed(&mut st, &["CHANNELS", "CHANNEL main 3", "CHANNEL newbies 1 topic", "ENDOFCHANNELS"]);
        assert_eq!(st.channel_list.get("main"), Some(&3));
        feed(&mut st, &["JOINFAILED secret\tPermission denied"]);
        assert!(st.server.iter().any(|l| l.text == "could not join #secret: Permission denied"));
        feed(&mut st, &["LEFT main alice"]);
        assert!(!st.channels.contains_key("main"));
        feed(&mut st, &["SAIDPRIVATE bob psst"]);
        assert_eq!(st.unread.get("@bob"), Some(&1));
        assert_eq!(st.alerts.last().map(|a| a.key.as_str()), Some("@bob"));
    }

    #[test]
    fn mentions_are_whole_words() {
        assert!(mentions("hi Alice!", "alice"));
        assert!(mentions("alice: there?", "alice"));
        assert!(!mentions("malice aforethought", "alice"));
        assert!(!mentions("alice_b is here", "alice"));
        assert!(mentions("ping [TAG]alice", "[TAG]alice"));
        let mut st = ChatState::new();
        feed(&mut st, &["ACCEPTED alice", "JOIN main", "SAID main bob hey alice look", "SAID main bob nothing here",
                        "SAID main alice alice talks to herself"]);
        assert_eq!(st.alerts.len(), 1);
        assert_eq!(st.alerts[0].title, "bob in #main");
    }

    #[test]
    fn history_is_bounded() {
        let mut st = ChatState::new();
        for i in 0..MAX_LINES + 50 {
            st.sys(&format!("{i}"));
        }
        assert_eq!(st.server.len(), MAX_LINES);
        assert_eq!(st.server[0].text, "50");
    }
}
