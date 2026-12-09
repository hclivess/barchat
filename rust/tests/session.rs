//! Sessions against the fake Teiserver (tests/fake_server.py, driven by tests/fake_ctl.py), the
//! same scenarios as the Python suite: login, channels, PMs, friends and presence, keepalive,
//! reconnect, a refused login never retried, the send rate cap, STLS, and the interface itself.
//! Everything is local: 127.0.0.1 only, demo users alice/alice, bob/bob, carol/carol.

use barchat::client::{Session, Settings, TlsMode, CLIENT_NAME, FALLBACK_STATUS_CLIENT_NAME, STATUS_CLIENT_NAME};
use barchat::protocol::password_hash;
use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

struct Fake {
    child: Child,
    stdin: ChildStdin,
    out: BufReader<ChildStdout>,
    port: u16,
}

fn python() -> String {
    std::env::var("BARCHAT_PYTHON").unwrap_or_else(|_| if cfg!(windows) { "python".into() } else { "python3".into() })
}

impl Fake {
    fn start() -> Fake {
        Fake::start_with(&[])
    }

    fn start_with(extra: &[&str]) -> Fake {
        let script = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("fake_ctl.py");
        let mut child = Command::new(python())
            .arg("-u")
            .arg(&script)
            .args(extra)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("python for the fake server (set BARCHAT_PYTHON)");
        let stdin = child.stdin.take().unwrap();
        let mut out = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        out.read_line(&mut line).unwrap();
        let port = line.trim().strip_prefix("PORT ").expect("PORT line").parse().unwrap();
        Fake { child, stdin, out, port }
    }

    fn ask(&mut self, cmd: &str) -> Value {
        writeln!(self.stdin, "{cmd}").unwrap();
        self.stdin.flush().unwrap();
        let mut line = String::new();
        self.out.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }

    fn log_lines(&mut self) -> Vec<(String, String)> {
        self.ask("log")
            .as_array()
            .unwrap()
            .iter()
            .map(|p| (p[0].as_str().unwrap().to_string(), p[1].as_str().unwrap().to_string()))
            .collect()
    }

    fn settings(&self) -> Settings {
        Settings {
            host: "127.0.0.1".into(),
            port: self.port,
            ping_every: Duration::from_millis(500),
            dead_after: Duration::from_secs(5),
            backoff_first: Duration::from_millis(300),
            backoff_max: Duration::from_secs(1),
            connect_timeout: Duration::from_secs(3),
            ..Settings::default()
        }
    }

    fn session(&self, user: &str, password: &str) -> Session {
        let mut s = Session::new(self.settings(), user, &password_hash(password), &format!("barchat-test-{user}"));
        s.start();
        s
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        let _ = writeln!(self.stdin, "close");
        let _ = self.stdin.flush();
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = self.child.try_wait() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
    }
}

const T: Duration = Duration::from_secs(10);

fn logged_in(user: &str, fake: &Fake, pw: &str) -> Session {
    let mut s = fake.session(user, pw);
    assert!(s.wait_for(T, |st| st.login_done), "{user} did not log in: {}", s.status);
    s
}

#[test]
fn login_sends_only_the_hash_and_names_the_client() {
    let mut fake = Fake::start();
    let mut a = logged_in("alice", &fake, "alice");
    assert_eq!(a.state.me.as_deref(), Some("alice"));
    assert!(a.status.starts_with("online as alice"));
    let logins = fake.ask("logins");
    assert_eq!(logins[0][0], "alice");
    assert_eq!(logins[0][1], CLIENT_NAME);
    assert_eq!(logins[0][2], "barchat-test-alice");
    let login = fake.log_lines().into_iter().find(|(_, l)| l.starts_with("LOGIN ")).unwrap().1;
    assert_eq!(login, format!("LOGIN alice {} 0 * {CLIENT_NAME}\tbarchat-test-alice", password_hash("alice")));
    // after LOGININFOEND: friends, requests, channel list
    assert!(a.wait_for(T, |st| st.friends.contains("bob") && st.channel_list.contains_key("main")));
    a.stop();
}

#[test]
fn wrong_password_is_denied_and_never_retried() {
    let mut fake = Fake::start();
    let mut s = fake.session("alice", "not-her-password");
    assert!(s.wait_for(T, |st| st.denied.is_some()));
    let deadline = Instant::now() + T;
    while s.conn.is_alive() && Instant::now() < deadline {
        s.pump();
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!s.conn.is_alive(), "the connection thread must stop after DENIED");
    assert!(s.conn.denied());
    // several backoff periods later still exactly one attempt
    std::thread::sleep(Duration::from_millis(1500));
    s.pump();
    assert_eq!(fake.ask("logins").as_array().unwrap().len(), 1);
    assert_eq!(s.status, "login denied");
    assert!(s.state.denied.as_deref().unwrap().contains("Invalid password"));
}

#[test]
fn channels_unread_me_refused_and_leave() {
    let mut fake = Fake::start();
    let mut a = logged_in("alice", &fake, "alice");
    let mut b = logged_in("bob", &fake, "bob");
    a.join("#main").unwrap();
    b.join("main").unwrap();
    assert!(a.wait_for(T, |st| st.channels.get("main").is_some_and(|c| c.members.contains("bob"))));
    assert!(b.wait_for(T, |st| st.channels.contains_key("main")));
    b.say("main", "hello channel").unwrap();
    b.say("main", "/me waves").unwrap();
    assert!(a.wait_for(T, |st| st.channels["main"].lines.iter().any(|l| l.who == "bob" && l.text == "waves")));
    assert_eq!(a.state.unread.get("#main"), Some(&2));
    a.state.set_active(Some("#main"));
    assert_eq!(a.state.unread.get("#main"), None);
    // a channel the server refuses
    a.join("secret").unwrap();
    assert!(a.wait_for(T, |st| st.server.iter().any(|l| l.text.contains("secret"))));
    assert!(!a.state.wanted.contains(&"secret".to_string()));
    // leave
    a.leave("main").unwrap();
    assert!(b.wait_for(T, |st| !st.channels["main"].members.contains("alice")));
    assert!(fake.ask("members main").as_array().unwrap().iter().all(|m| m != "alice"));
    assert!(!a.state.wanted.contains(&"main".to_string()));
}

#[test]
fn private_messages_both_ways_with_the_echo() {
    let fake = Fake::start();
    let mut a = logged_in("alice", &fake, "alice");
    let mut b = logged_in("bob", &fake, "bob");
    a.pm("bob", "hi bob").unwrap();
    assert!(b.wait_for(T, |st| st.pms.get("alice").is_some_and(|v| v.iter().any(|l| l.text == "hi bob"))));
    assert_eq!(b.state.unread.get("@alice"), Some(&1));
    assert_eq!(b.state.alerts.last().map(|x| x.key.as_str()), Some("@alice"));
    assert!(a.wait_for(T, |st| st.pms["bob"].iter().any(|l| l.who == "alice" && l.text == "hi bob")));
    // a long message arrives in pieces, none over the limit
    let long = "word ".repeat(120);
    a.pm("bob", &long).unwrap();
    assert!(b.wait_for(T, |st| st.pms["alice"].len() >= 4));
    assert!(b.state.pms["alice"].iter().all(|l| l.text.chars().count() <= 256));
}

#[test]
fn friends_presence_requests_accept_unfriend_and_away() {
    let fake = Fake::start();
    // statuses reach only a lobby the server lists by name (only_a_lobby_the_server_lists_hears_players_statuses)
    let mut a = Session::with_client(fake.settings(), "alice", &password_hash("alice"), "barchat-test-alice", STATUS_CLIENT_NAME, None);
    a.start();
    assert!(a.wait_for(T, |st| st.login_done), "alice: {}", a.status);
    assert!(a.wait_for(T, |st| st.friends.contains("bob")));
    assert_eq!(a.state.presence("bob"), "offline");
    let mut b = logged_in("bob", &fake, "bob");
    assert!(a.wait_for(T, |st| st.presence("bob") == "online"));
    b.set_away(true);
    assert!(a.wait_for(T, |st| st.presence("bob") == "away"));
    b.set_away(false);
    assert!(a.wait_for(T, |st| st.presence("bob") == "online"));
    // carol asks, alice accepts
    let mut c = logged_in("carol", &fake, "carol");
    c.friend("FRIENDREQUEST", "alice").unwrap();
    assert!(a.wait_for(T, |st| st.requests.contains("carol")));
    a.friend("ACCEPTFRIENDREQUEST", "carol").unwrap();
    assert!(a.wait_for(T, |st| st.friends.contains("carol") && !st.requests.contains("carol")));
    assert!(c.wait_for(T, |st| st.friends.contains("alice")));
    a.friend("UNFRIEND", "carol").unwrap();
    assert!(a.wait_for(T, |st| !st.friends.contains("carol")));
    drop(b);
    assert!(a.wait_for(T, |st| st.presence("bob") == "offline"));
}

#[test]
fn keepalive_pings_when_quiet() {
    let mut fake = Fake::start();
    let mut a = logged_in("alice", &fake, "alice");
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && a.conn.pings_sent() < 2 {
        a.pump();
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(a.conn.pings_sent() >= 2);
    assert!(fake.log_lines().iter().any(|(_, l)| l == "PING"));
    assert!(a.conn.is_alive());
}

#[test]
fn reconnects_rejoins_and_keeps_history() {
    let mut fake = Fake::start();
    let mut a = logged_in("alice", &fake, "alice");
    a.join("main").unwrap();
    a.say("main", "before the drop").unwrap();
    assert!(a.wait_for(T, |st| st.channels.get("main").is_some_and(|c| c.lines.iter().any(|l| l.text == "before the drop"))));
    fake.ask("kick alice");
    assert!(a.wait_for(T, |st| !st.logged_in));
    assert!(a.state.channels["main"].lines.iter().any(|l| l.text == "before the drop"), "history kept");
    assert!(a.wait_for(T, |st| st.login_done));
    let deadline = Instant::now() + T;
    while Instant::now() < deadline && !fake.ask("members main").as_array().unwrap().iter().any(|m| m == "alice") {
        a.pump();
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(fake.ask("members main").as_array().unwrap().iter().any(|m| m == "alice"), "rejoined #main");
    assert!(a.state.channels["main"].lines.iter().any(|l| l.text == "before the drop"));
    assert_eq!(fake.ask("logins").as_array().unwrap().len(), 2);
}

#[test]
fn sends_within_the_rate_cap() {
    let mut fake = Fake::start();
    let mut a = logged_in("alice", &fake, "alice");
    a.join("main").unwrap();
    assert!(a.wait_for(T, |st| st.channels.contains_key("main")));
    std::thread::sleep(Duration::from_millis(500)); // let the bucket refill a little
    fake.ask("clearlog");
    for i in 0..60 {
        a.say("main", &format!("flood {i}")).unwrap();
    }
    std::thread::sleep(Duration::from_millis(1000));
    let first = fake.log_lines().iter().filter(|(_, l)| l.starts_with("SAY main flood")).count();
    // the burst (20) plus what two tokens a second refill, never the whole queue at once
    assert!((12..=24).contains(&first), "sent {first} in the first second");
    a.pump();
    assert!(a.conn.is_alive(), "not disconnected for flooding");
}

#[cfg(feature = "tls")]
fn openssl() -> Option<String> {
    for c in ["openssl", "C:/Program Files/Git/mingw64/bin/openssl.exe", "/mingw64/bin/openssl"] {
        if Command::new(c).arg("version").output().is_ok_and(|o| o.status.success()) {
            return Some(c.to_string());
        }
    }
    None
}

#[cfg(feature = "tls")]
#[test]
fn stls_upgrade_with_a_throwaway_ca() {
    let Some(ssl) = openssl() else {
        eprintln!("openssl not found: STLS test skipped");
        return;
    };
    let dir = std::env::temp_dir().join(format!("barchat-stls-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let p = |n: &str| dir.join(n).to_string_lossy().to_string();
    let run = |args: &[&str]| {
        let o = Command::new(&ssl).args(args).output().unwrap();
        assert!(o.status.success(), "openssl {args:?}: {}", String::from_utf8_lossy(&o.stderr));
    };
    std::fs::write(dir.join("leaf.ext"), "subjectAltName=IP:127.0.0.1\nbasicConstraints=CA:FALSE\n").unwrap();
    run(&["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2", "-subj", "/CN=barchat test CA", "-keyout", &p("ca.key"), "-out", &p("ca.pem")]);
    run(&["req", "-newkey", "rsa:2048", "-nodes", "-subj", "/CN=127.0.0.1", "-keyout", &p("leaf.key"), "-out", &p("leaf.csr")]);
    run(&["x509", "-req", "-in", &p("leaf.csr"), "-CA", &p("ca.pem"), "-CAkey", &p("ca.key"), "-CAcreateserial", "-days", "2", "-extfile", &p("leaf.ext"), "-out", &p("leaf.pem")]);
    let mut fake = Fake::start_with(&[&p("leaf.pem"), &p("leaf.key")]);
    let mut s = fake.settings();
    s.tls = TlsMode::Stls;
    s.cafile = Some(p("ca.pem"));
    let mut a = Session::new(s, "alice", &password_hash("alice"), "barchat-test-alice");
    a.start();
    assert!(a.wait_for(T, |st| st.login_done), "STLS login failed: {}", a.status);
    let log = fake.log_lines();
    assert_eq!(log[0].1, "STLS");
    assert!(log.iter().any(|(_, l)| l.starts_with("LOGIN alice ")));
    a.stop();
    // without our CA the certificate is refused before anything is sent
    let mut s = fake.settings();
    s.tls = TlsMode::Stls;
    let mut b = Session::new(s, "bob", &password_hash("bob"), "barchat-test-bob");
    b.start();
    assert!(!b.wait_for(Duration::from_secs(2), |st| st.logged_in));
    assert!(b.state.server.iter().any(|l| l.text.to_lowercase().contains("certificate")), "{:?}", b.state.server.last());
    b.stop();
    assert_eq!(fake.ask("logins").as_array().unwrap().len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn stls_refused_by_a_plain_server_is_an_error() {
    let fake = Fake::start();
    let mut s = fake.settings();
    s.tls = TlsMode::Stls;
    let mut a = Session::new(s, "alice", &password_hash("alice"), "barchat-test-alice");
    a.start();
    assert!(a.wait_for(T, |st| st.server.iter().any(|l| l.text.contains("STLS"))));
    assert!(!a.state.logged_in);
}

#[test]
fn the_interface_logs_in_talks_and_logs_out() {
    // the same run the release builds do on themselves (BARCHAT_SELFTEST)
    let fake = Fake::start();
    barchat::selftest::run(&format!("127.0.0.1:{}", fake.port)).unwrap();
}

#[test]
fn self_test_refuses_anything_but_this_machine() {
    let e = barchat::selftest::run("server4.beyondallreason.info:8200").unwrap_err();
    assert!(e.contains("refusing"), "{e}");
}

/// Pump until `ok(session)` holds (the connection's own state, not only the chat's).
fn until(s: &mut Session, d: Duration, mut ok: impl FnMut(&Session) -> bool) -> bool {
    let deadline = Instant::now() + d;
    while Instant::now() < deadline {
        s.pump();
        if ok(s) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    s.pump();
    ok(s)
}

#[test]
fn a_login_elsewhere_keeps_us_out() {
    // two copies (or BAR's lobby and barchat) on one account: each login logs the other out, so the
    // one logged out must not log back in, or the two take turns for ever
    let mut fake = Fake::start();
    let mut first = logged_in("alice", &fake, "alice");
    let mut second = logged_in("alice", &fake, "alice");
    assert!(until(&mut first, T, |s| !s.conn.is_alive()), "the first copy stopped: {}", first.status);
    assert!(first.conn.replaced());
    assert_eq!(first.status, "logged in elsewhere");
    // longer than the test's whole reconnect delay: nobody logs back in
    until(&mut second, Duration::from_millis(1500), |_| false);
    assert!(second.state.logged_in, "the second stays in");
    assert_eq!(fake.ask("logins").as_array().unwrap().len(), 2, "nobody logged back in");
}

static BAR_UP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

fn bar_up() -> bool {
    BAR_UP.load(std::sync::atomic::Ordering::SeqCst)
}

#[test]
fn waits_while_bar_runs_unless_told_to_log_in() {
    let mut fake = Fake::start();
    let settings = Settings { hold: Some(bar_up), ..fake.settings() };
    let mut s = Session::new(settings, "bob", &password_hash("bob"), "barchat-test-bob");
    s.start();
    assert!(until(&mut s, T, |s| s.conn.holding()), "holding: {}", s.status);
    assert!(s.status.starts_with("waiting for BAR"), "{}", s.status);
    assert_eq!(fake.ask("logins").as_array().unwrap().len(), 0, "BAR keeps its login");
    s.conn.connect_now();
    assert!(s.wait_for(T, |st| st.login_done), "logged in when told: {}", s.status);
    assert!(!s.conn.holding());
}

#[test]
fn only_a_lobby_the_server_lists_hears_players_statuses() {
    // teiserver sends others' statuses only to the lobbies it lists by name (fake_server.py does the same)
    let fake = Fake::start();
    let mut alice = Session::with_client(fake.settings(), "alice", &password_hash("alice"), "barchat-test-alice", STATUS_CLIENT_NAME, None);
    alice.start();
    assert!(alice.wait_for(T, |st| st.login_done), "alice: {}", alice.status);
    let mut bob = logged_in("bob", &fake, "bob");
    assert!(alice.wait_for(T, |st| st.presence("bob") == "online"), "alice sees bob as {}", alice.state.presence("bob"));
    assert!(bob.wait_for(T, |st| st.users.contains_key("alice")));
    assert_eq!(bob.state.presence("alice"), "logged in", "a plain barchat login is told no status");
    bob.set_away(true);
    assert!(alice.wait_for(T, |st| st.presence("bob") == "away"), "alice sees bob as {}", alice.state.presence("bob"));
    alice.set_away(true);
    assert!(!bob.wait_for(Duration::from_millis(500), |st| st.presence("alice") == "away"));
}

fn alice_with_fallback(fake: &Fake) -> Session {
    // a reconnect delay far longer than the waits below: the fallback login must not wait for it
    let settings = Settings { backoff_first: Duration::from_secs(60), backoff_max: Duration::from_secs(60), ..fake.settings() };
    let mut alice = Session::with_client(settings, "alice", &password_hash("alice"), "barchat-test-alice", STATUS_CLIENT_NAME, None)
        .with_fallback(FALLBACK_STATUS_CLIENT_NAME);
    alice.start();
    alice
}

fn lobbies_of(fake: &mut Fake, user: &str) -> Vec<String> {
    fake.ask("logins").as_array().unwrap().iter().filter(|l| l[0] == user).map(|l| l[1].as_str().unwrap().to_string()).collect()
}

#[test]
fn a_server_that_lists_barchat_sends_statuses_to_its_own_name() {
    let mut fake = Fake::start();
    let mut carol = logged_in("carol", &fake, "carol");
    carol.set_away(true);
    let mut alice = alice_with_fallback(&fake);
    assert!(alice.wait_for(T, |st| st.login_done), "alice: {}", alice.status);
    assert_eq!(alice.state.presence("carol"), "away", "the login's own statuses");
    assert!(alice.wait_for(T, |st| st.friends.contains("bob")), "the post-login requests went out");
    assert_eq!(lobbies_of(&mut fake, "alice"), vec![STATUS_CLIENT_NAME.to_string()], "no second login");
    assert_eq!(alice.client_name(), STATUS_CLIENT_NAME);
    assert!(STATUS_CLIENT_NAME.starts_with("barchat-"), "teiserver reads it as \"barchat\"");
}

#[test]
fn a_server_that_does_not_list_barchat_yet_gets_the_fallback_name() {
    let mut fake = Fake::start();
    fake.ask("lobbies LuaLobby Chobby,skylobby,modlobby");
    let mut carol = logged_in("carol", &fake, "carol");
    carol.set_away(true);
    let mut alice = alice_with_fallback(&fake);
    assert!(alice.wait_for(T, |st| st.server.iter().any(|l| l.text.contains("logging in again as"))), "alice: {}", alice.status);
    assert!(alice.wait_for(T, |st| st.login_done && st.presence("carol") == "away"), "alice sees carol as {}", alice.state.presence("carol"));
    assert!(alice.wait_for(T, |st| st.friends.contains("bob")), "the post-login requests went out after the second login");
    assert_eq!(lobbies_of(&mut fake, "alice"), vec![STATUS_CLIENT_NAME.to_string(), FALLBACK_STATUS_CLIENT_NAME.to_string()]);
    assert_eq!(alice.client_name(), FALLBACK_STATUS_CLIENT_NAME, "kept for later reconnects");
}
