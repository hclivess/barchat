//! SpringRTS lobby protocol as spoken by Teiserver: line framing, parsing and command building.
//!
//! Pure functions only (no sockets), so everything here is unit-tested directly.
//! Port of `barchat/protocol.py`; sources (read 2026-12-08):
//! - teiserver lib/teiserver/protocols/spring/spring_in.ex   (what the server accepts)
//! - teiserver lib/teiserver/protocols/spring/spring_out.ex  (what the server sends)
//! - teiserver lib/teiserver/protocols/spring/spring.ex      (CLIENTSTATUS bit layout)
//! - BYAR-Chobby libs/liblobby/lobby/interface.lua           (how the official client logs in)

use base64::Engine;
use std::collections::HashMap;

/// Teiserver's SAY handler keeps at most 257 characters (String.slice(0..256)); we split before that.
pub const MAX_MESSAGE: usize = 256;

/// The lobby protocol's password form: base64(md5(password)). Teiserver: Login.try_md5_login.
pub fn password_hash(password: &str) -> String {
    let digest = md5::compute(password.as_bytes());
    base64::engine::general_purpose::STANDARD.encode(digest.0)
}

/// No CR/LF/tab may reach the wire: a newline inside a message would start a new command.
/// Runs of CR/LF/tab become one space, then the ends are trimmed (Python `str.strip`).
pub fn clean_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_run = false;
    for c in text.chars() {
        if c == '\r' || c == '\n' || c == '\t' {
            if !in_run {
                out.push(' ');
                in_run = true;
            }
        } else {
            out.push(c);
            in_run = false;
        }
    }
    out.trim().to_string()
}

/// Cut a message into parts of at most `limit` characters (code points, as the server counts),
/// at the last space before the limit when there is one.
pub fn split_message(text: &str, limit: usize) -> Vec<String> {
    let mut text: Vec<char> = clean_text(text).chars().collect();
    let mut parts = Vec::new();
    while text.len() > limit {
        let cut = text[..limit].iter().rposition(|&c| c == ' ').filter(|&i| i > 0).unwrap_or(limit);
        let head: String = text[..cut].iter().collect();
        parts.push(head.trim_end().to_string());
        let rest: String = text[cut..].iter().collect();
        text = rest.trim_start().chars().collect();
    }
    if !text.is_empty() {
        parts.push(text.iter().collect());
    }
    parts
}

/// Usernames and channel names are single tokens on the wire.
pub fn check_token<'a>(value: &'a str, what: &str) -> Result<&'a str, String> {
    if value.is_empty() || value.chars().any(char::is_whitespace) {
        return Err(format!("{what} must be non-empty and contain no spaces"));
    }
    Ok(value)
}

fn chan(channel: &str) -> Result<&str, String> {
    check_token(channel.trim_start_matches('#'), "channel")
}

// ---------------------------------------------------------------- outgoing

/// `LOGIN userName password cpu localIP {lobbyNameAndVersion [\t userID]}`.
///
/// Teiserver regex: `^(\S+) (\S+) (0) ([0-9\.\*]+) ([^\t]+)?\t?([^\t]+)?\t?([^\t]+)?`
/// It refuses a login whose second tab field (lobby_hash / userID) is empty or "0 0"
/// (Login.try_md5_login: "LobbyHash/UserID missing in login"). Chobby sends hashes of the
/// machine's MAC address and system info there; barchat sends a random per-install id instead,
/// which identifies this installation and nothing about the hardware.
pub fn cmd_login(user: &str, pw_hash: &str, client_name: &str, install_id: &str) -> Result<String, String> {
    check_token(user, "username")?;
    Ok(format!("LOGIN {user} {pw_hash} 0 * {}\t{}", clean_text(client_name), clean_text(install_id)))
}

pub fn cmd_join(channel: &str) -> Result<String, String> {
    Ok(format!("JOIN {}", chan(channel)?))
}

pub fn cmd_leave(channel: &str) -> Result<String, String> {
    Ok(format!("LEAVE {}", chan(channel)?))
}

pub fn cmd_say(channel: &str, text: &str) -> Result<Vec<String>, String> {
    let c = chan(channel)?;
    Ok(split_message(text, MAX_MESSAGE).into_iter().map(|p| format!("SAY {c} {p}")).collect())
}

pub fn cmd_sayex(channel: &str, text: &str) -> Result<Vec<String>, String> {
    let c = chan(channel)?;
    Ok(split_message(text, MAX_MESSAGE).into_iter().map(|p| format!("SAYEX {c} {p}")).collect())
}

pub fn cmd_sayprivate(user: &str, text: &str) -> Result<Vec<String>, String> {
    check_token(user, "username")?;
    Ok(split_message(text, MAX_MESSAGE).into_iter().map(|p| format!("SAYPRIVATE {user} {p}")).collect())
}

pub const FRIEND_VERBS: [&str; 4] = ["FRIENDREQUEST", "ACCEPTFRIENDREQUEST", "DECLINEFRIENDREQUEST", "UNFRIEND"];

/// FRIENDREQUEST / ACCEPTFRIENDREQUEST / DECLINEFRIENDREQUEST / UNFRIEND userName=<name>.
pub fn cmd_friend(verb: &str, user: &str) -> Result<String, String> {
    if !FRIEND_VERBS.contains(&verb) {
        return Err(format!("unknown friend command {verb}"));
    }
    Ok(format!("{verb} userName={}", check_token(user, "username")?))
}

// ---------------------------------------------------------------- incoming

/// CLIENTSTATUS bits (teiserver spring.ex create_client_status):
/// b0 in game, b1 away, b2..b4 rank, b5 moderator, b6 bot.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Status {
    pub in_game: bool,
    pub away: bool,
    pub rank: u8,
    pub moderator: bool,
    pub bot: bool,
}

impl Status {
    pub fn from_bits(v: i64) -> Status {
        Status {
            in_game: v & 1 != 0,
            away: v & 2 != 0,
            rank: ((v >> 2) & 7) as u8,
            moderator: v & 32 != 0,
            bot: v & 64 != 0,
        }
    }

    pub fn parse(value: &str) -> Option<Status> {
        value.trim().parse::<i64>().ok().map(Status::from_bits)
    }

    pub fn encode(&self) -> i64 {
        (self.in_game as i64)
            | (self.away as i64) << 1
            | ((self.rank & 7) as i64) << 2
            | (self.moderator as i64) << 5
            | (self.bot as i64) << 6
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub cmd: String,
    pub args: String,
    pub msg_id: Option<u64>,
}

impl Message {
    /// The first n-1 space-separated words, then the rest (which may contain spaces).
    pub fn split(&self, n: usize) -> Vec<String> {
        let mut parts: Vec<String> =
            if self.args.is_empty() { Vec::new() } else { self.args.splitn(n, ' ').map(str::to_string).collect() };
        while parts.len() < n {
            parts.push(String::new());
        }
        parts
    }
}

pub fn parse_line(line: &str) -> Option<Message> {
    let mut line = line.trim_end_matches(['\r', '\n']);
    if line.is_empty() {
        return None;
    }
    let mut msg_id = None;
    if let Some(rest) = line.strip_prefix('#') {
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 && rest.as_bytes().get(digits) == Some(&b' ') {
            msg_id = rest[..digits].parse().ok();
            line = &rest[digits + 1..];
        }
    }
    let (cmd, args) = line.split_once(' ').unwrap_or((line, ""));
    Some(Message { cmd: cmd.to_string(), args: args.to_string(), msg_id })
}

/// `userName=foo\tother=bar` -> map (FRIENDLIST and friends use this form).
pub fn kv(args: &str) -> HashMap<String, String> {
    args.split(['\t', ' '])
        .filter_map(|part| part.split_once('=').map(|(k, v)| (k.to_string(), v.to_string())))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_hash_is_base64_md5() {
        // md5("alice") = 6384e2b2184bcbf58eccf10ca7a6563c
        assert_eq!(password_hash("alice"), "Y4TishhLy/WOzPEMp6ZWPA==");
    }

    #[test]
    fn login_line_matches_teiserver_form() {
        let line = cmd_login("alice", &password_hash("pw"), "barchat 0.1", "barchat-abc").unwrap();
        // ^(\S+) (\S+) (0) ([0-9\.\*]+) ([^\t]+)?\t?([^\t]+)?  checked by hand, no regex crate
        let rest = line.strip_prefix("LOGIN ").unwrap();
        let (head, user_id) = rest.split_once('\t').unwrap();
        let f: Vec<&str> = head.splitn(5, ' ').collect();
        assert_eq!(f[0], "alice");
        assert!(!f[1].is_empty() && !f[1].contains(char::is_whitespace));
        assert_eq!(f[2], "0");
        assert!(f[3].chars().all(|c| c.is_ascii_digit() || c == '.' || c == '*'));
        assert_eq!(f[4], "barchat 0.1");
        assert_eq!(user_id, "barchat-abc");
        assert!(cmd_login("al ice", "h", "x", "y").is_err());
    }

    #[test]
    fn status_bits() {
        let st = Status::from_bits(1 | 2 | (5 << 2) | 32 | 64);
        assert_eq!((st.in_game, st.away, st.rank, st.moderator, st.bot), (true, true, 5, true, true));
        assert_eq!(Status::from_bits(st.encode()), st);
        assert!(!Status::parse("0").unwrap().in_game);
        assert!(Status::parse("x").is_none());
    }

    #[test]
    fn parse_line_with_msg_id() {
        let m = parse_line("#12 SAID main bob hello there\r\n").unwrap();
        assert_eq!((m.msg_id, m.cmd.as_str()), (Some(12), "SAID"));
        assert_eq!(m.split(3), vec!["main", "bob", "hello there"]);
        assert!(parse_line("\r\n").is_none());
        let m = parse_line("LOGININFOEND").unwrap();
        assert_eq!((m.cmd.as_str(), m.args.as_str(), m.msg_id), ("LOGININFOEND", "", None));
        assert_eq!(m.split(2), vec!["", ""]);
    }

    #[test]
    fn no_command_injection() {
        let lines = cmd_say("main", "hi\nSAYPRIVATE bob pwned").unwrap();
        assert_eq!(lines.len(), 1);
        assert!(!lines[0].contains('\n') && !lines[0].contains('\r'));
        assert!(cmd_sayprivate("bob x", "hi").is_err());
        assert!(cmd_join("a b").is_err());
        assert!(cmd_friend("UNFRIEND", "").is_err());
        assert!(cmd_friend("KICK", "bob").is_err());
        assert_eq!(clean_text(" a\r\n\tb\rc "), "a b c");
    }

    #[test]
    fn split_long_message() {
        let text = "word ".repeat(200);
        let parts = split_message(&text, MAX_MESSAGE);
        assert!(parts.iter().all(|p| p.chars().count() <= 256));
        assert_eq!(parts.join(" "), text.trim());
        // no space at all: hard cut; multi-byte characters counted as one
        let long = "é".repeat(600);
        let parts = split_message(&long, MAX_MESSAGE);
        assert_eq!(parts.iter().map(|p| p.chars().count()).collect::<Vec<_>>(), vec![256, 256, 88]);
    }

    #[test]
    fn kv_and_friend_commands() {
        let m = kv("userName=foo\tother=bar baz=1");
        assert_eq!(m.get("userName").map(String::as_str), Some("foo"));
        assert_eq!(m.get("baz").map(String::as_str), Some("1"));
        assert_eq!(cmd_friend("ACCEPTFRIENDREQUEST", "bob").unwrap(), "ACCEPTFRIENDREQUEST userName=bob");
        assert_eq!(cmd_join("#main").unwrap(), "JOIN main");
    }
}
