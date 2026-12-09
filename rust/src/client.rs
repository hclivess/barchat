//! The connection: one background thread per session that connects, logs in, reads lines, sends
//! queued commands within the server's rate limit, keeps the link alive with PING and reconnects
//! after a drop. Everything it learns goes into a channel that the GUI thread drains (`Session::pump`).
//! Port of `barchat/client.py`.
//!
//! Server rules followed (teiserver, read 2026-12-08):
//! - 200 commands a minute per connection, else "Flood protection" and a disconnect
//!   (teiserver_configs.ex "teiserver.Spring rate limit per minute", spring_tcp_server.ex flood_protect?).
//!   Everything we send waits in a queue and goes out at most SEND_PER_MIN a minute (bursts of
//!   SEND_BURST); both can be changed live (Options > Flood protection), never to the server's limit.
//! - The server drops a connection silent for 120 s (config.exs heartbeat_timeout); Chobby PINGs
//!   every 30 s (interface_shared.lua SafeUpdate). We do the same.
//! - 3 login attempts per refresh window ("system.Login limit count", login.ex login_flood_check):
//!   reconnects back off from 15 s (Chobby's reconnectionDelay) and never retry a DENIED login.
//! - Logging in where you are already logged in disconnects the other session (login.ex
//!   "Already logged in").

use crate::protocol::{cmd_friend, cmd_join, cmd_leave, cmd_login, cmd_say, cmd_sayex, cmd_sayprivate, parse_line, Message};
use crate::state::{Changed, ChatState};
use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// BAR launcher config.json / chobby_config.json
pub const DEFAULT_HOST: &str = "server4.beyondallreason.info";
pub const DEFAULT_PORT: u16 = 8200;

/// the server's limit: commands a minute per connection (teiserver_configs.ex)
pub const SERVER_PER_MIN: f64 = 200.0;
/// our default, well below the server's limit
pub const SEND_PER_MIN: f64 = 120.0;
pub const SEND_BURST: f64 = 20.0;
/// How often a held login asks again whether BAR is still running (one process list each time).
pub const HOLD_EVERY: Duration = Duration::from_secs(5);

/// A send rate the server accepts: 1 a minute up to one below its limit; a burst of 1 up to a
/// minute's worth.
pub fn clamp_rate(per_min: f64, burst: f64) -> (f64, f64) {
    let p = per_min.clamp(1.0, SERVER_PER_MIN - 1.0);
    (p, burst.clamp(1.0, p))
}

#[cfg(test)]
mod rate_tests {
    #[test]
    fn rate_stays_below_the_server_limit() {
        assert_eq!(super::clamp_rate(500.0, 900.0), (199.0, 199.0));
        assert_eq!(super::clamp_rate(0.0, 0.0), (1.0, 1.0));
        assert_eq!(super::clamp_rate(60.0, 80.0), (60.0, 60.0));
    }
}

/// barchat's name and version (window title), and the lobby name in LOGIN when barchat does not
/// ask for every player's status: teiserver reads it as "barchat " (with the space), which it
/// does not list.
pub const CLIENT_NAME: &str = concat!("barchat ", env!("CARGO_PKG_VERSION"));
/// The name barchat logs in with when it wants every player's status. Teiserver sends other
/// players' CLIENTSTATUS (in game, away) and battle joins only to the lobbies it lists by name
/// (spring_in.ex @optimisation_level: "LuaLobby Chobby", "skylobby", "modlobby", and "barchat"
/// since teiserver#1865), read as the name's leading letters and spaces (login.ex), so
/// "barchat-0.5.6" counts as barchat. Any other name gets only bots', moderators' and its own
/// battle's.
pub const STATUS_CLIENT_NAME: &str = concat!("barchat-", env!("CARGO_PKG_VERSION"));
/// The fallback for a server that does not list "barchat" yet: it counts as skylobby and still
/// says what it is. Session::with_fallback switches to it when the login shows no statuses.
pub const FALLBACK_STATUS_CLIENT_NAME: &str = concat!("skylobby-barchat ", env!("CARGO_PKG_VERSION"));

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TlsMode {
    /// plain TCP, like the official client (server4 offers nothing else today)
    None,
    /// STLS: upgrade on the same port
    Stls,
    /// direct TLS port
    Tls,
}

impl TlsMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            TlsMode::None => "none",
            TlsMode::Stls => "stls",
            TlsMode::Tls => "tls",
        }
    }
    pub fn parse(s: &str) -> TlsMode {
        match s {
            "stls" => TlsMode::Stls,
            "tls" => TlsMode::Tls,
            _ => TlsMode::None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Settings {
    pub host: String,
    pub port: u16,
    pub tls: TlsMode,
    /// extra CA (PEM) to trust; the tests use a throwaway one
    pub cafile: Option<String>,
    /// seconds without sending anything before a PING
    pub ping_every: Duration,
    /// seconds without receiving anything before the link counts as dropped
    pub dead_after: Duration,
    pub backoff_first: Duration,
    pub backoff_max: Duration,
    pub connect_timeout: Duration,
    /// Asked before every connect: while it says yes (BAR is running, logged in to this account),
    /// barchat waits, because logging in would log BAR out (the server allows one login per
    /// account). `Connection::connect_now` skips it once.
    pub hold: Option<fn() -> bool>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            host: DEFAULT_HOST.to_string(),
            port: DEFAULT_PORT,
            tls: TlsMode::None,
            cafile: None,
            ping_every: Duration::from_secs(30),
            dead_after: Duration::from_secs(75),
            backoff_first: Duration::from_secs(15),
            backoff_max: Duration::from_secs(300),
            connect_timeout: Duration::from_secs(15),
            hold: None,
        }
    }
}

#[derive(Debug, Clone)]
pub enum Event {
    Status(String),
    Connected,
    Line(Message),
    Dropped(String),
    Stopped,
}

// ------------------------------------------------------------------ streams

enum Stream {
    Plain(TcpStream),
    #[cfg(feature = "tls")]
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
}

impl Stream {
    fn tcp(&self) -> &TcpStream {
        match self {
            Stream::Plain(s) => s,
            #[cfg(feature = "tls")]
            Stream::Tls(s) => s.get_ref(),
        }
    }
    fn set_timeout(&self, d: Duration) -> io::Result<()> {
        self.tcp().set_read_timeout(Some(d.max(Duration::from_millis(1))))
    }
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Stream::Plain(s) => s.read(buf),
            #[cfg(feature = "tls")]
            Stream::Tls(s) => s.read(buf),
        }
    }
    fn write_line(&mut self, line: &str) -> io::Result<()> {
        let mut data = Vec::with_capacity(line.len() + 1);
        data.extend_from_slice(line.as_bytes());
        data.push(b'\n');
        match self {
            Stream::Plain(s) => s.write_all(&data),
            #[cfg(feature = "tls")]
            Stream::Tls(s) => {
                s.write_all(&data)?;
                s.flush()
            }
        }
    }
}

fn is_timeout(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut)
}

#[cfg(feature = "tls")]
fn tls_wrap(tcp: TcpStream, s: &Settings) -> io::Result<Stream> {
    use rustls::pki_types::pem::PemObject;
    use rustls::pki_types::{CertificateDer, ServerName};
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    if let Some(ca) = &s.cafile {
        for cert in CertificateDer::pem_file_iter(ca).map_err(|e| io::Error::other(format!("CA file: {e}")))? {
            let cert = cert.map_err(|e| io::Error::other(format!("CA file: {e}")))?;
            roots.add(cert).map_err(|e| io::Error::other(format!("CA file: {e}")))?;
        }
    }
    // ring rather than aws-lc-rs: no C toolchain (cmake, nasm) needed on any of the three systems.
    // rustls 0.23.48 marks it deprecated only because ring lacks post-quantum key exchange.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(io::Error::other)?
        .with_root_certificates(roots)
        .with_no_client_auth();
    let name = ServerName::try_from(s.host.clone()).map_err(|e| io::Error::other(format!("server name: {e}")))?;
    let conn = rustls::ClientConnection::new(Arc::new(config), name).map_err(io::Error::other)?;
    let mut stream = rustls::StreamOwned::new(conn, tcp);
    // finish the handshake now so a certificate failure is reported before anything is sent
    stream.get_ref().set_read_timeout(Some(s.connect_timeout))?;
    while stream.conn.is_handshaking() {
        stream.conn.complete_io(&mut stream.sock)?;
    }
    Ok(Stream::Tls(Box::new(stream)))
}

#[cfg(not(feature = "tls"))]
fn tls_wrap(_tcp: TcpStream, _s: &Settings) -> io::Result<Stream> {
    Err(io::Error::other("this build has no TLS support"))
}

struct LineReader {
    buf: Vec<u8>,
    closed: bool,
}

impl LineReader {
    fn new() -> LineReader {
        LineReader { buf: Vec::new(), closed: false }
    }

    /// Whatever complete lines arrive within `timeout` (possibly none).
    fn lines(&mut self, s: &mut Stream, timeout: Duration) -> Vec<String> {
        let mut chunk = [0u8; 65536];
        if s.set_timeout(timeout).is_err() {
            self.closed = true;
            return Vec::new();
        }
        match s.read(&mut chunk) {
            Ok(0) => {
                self.closed = true;
                return Vec::new();
            }
            Ok(n) => self.buf.extend_from_slice(&chunk[..n]),
            Err(e) if is_timeout(&e) || e.kind() == io::ErrorKind::Interrupted => return Vec::new(),
            Err(_) => {
                self.closed = true;
                return Vec::new();
            }
        }
        let mut out = Vec::new();
        while let Some(i) = self.buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=i).collect();
            out.push(String::from_utf8_lossy(&line[..line.len() - 1]).trim_end_matches('\r').to_string());
        }
        out
    }

    /// One line, reading one byte at a time so nothing after it is swallowed (before a TLS upgrade).
    fn readline(&mut self, s: &mut Stream, timeout: Duration) -> Option<String> {
        let deadline = Instant::now() + timeout;
        while !self.buf.contains(&b'\n') {
            let now = Instant::now();
            if self.closed || now > deadline {
                return None;
            }
            s.set_timeout(deadline - now).ok()?;
            let mut b = [0u8; 1];
            match s.read(&mut b) {
                Ok(0) => {
                    self.closed = true;
                    return None;
                }
                Ok(_) => self.buf.push(b[0]),
                Err(e) if is_timeout(&e) || e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    self.closed = true;
                    return None;
                }
            }
        }
        let i = self.buf.iter().position(|&b| b == b'\n')?;
        let line: Vec<u8> = self.buf.drain(..=i).collect();
        Some(String::from_utf8_lossy(&line[..line.len() - 1]).trim_end_matches('\r').to_string())
    }
}

// ------------------------------------------------------------------ connection

struct Shared {
    out: Mutex<VecDeque<String>>,
    halt: Mutex<bool>,
    halt_cv: Condvar,
    sock: Mutex<Option<TcpStream>>,
    denied: AtomicBool,
    pings_sent: AtomicUsize,
    /// (commands a minute, burst), read by the sending loop every turn
    rate: Mutex<(f64, f64)>,
    /// the server logged us out because this account logged in somewhere else
    replaced: AtomicBool,
    /// waiting for BAR to close before logging in
    holding: AtomicBool,
    /// "Log in now": connect without waiting, once
    force: AtomicBool,
    /// the lobby name LOGIN sends (the fallback can replace it between connections)
    client_name: Mutex<String>,
}

impl Shared {
    fn halted(&self) -> bool {
        *self.halt.lock().unwrap()
    }
    fn close(&self) {
        if let Some(s) = self.sock.lock().unwrap().take() {
            let _ = s.shutdown(Shutdown::Both);
        }
    }
    /// Wait up to `d`; true if halted meanwhile.
    fn wait_halt(&self, d: Duration) -> bool {
        let g = self.halt.lock().unwrap();
        let (g, _) = self.halt_cv.wait_timeout_while(g, d, |h| !*h && !self.force.load(Ordering::SeqCst)).unwrap();
        *g
    }
}

type Waker = Arc<dyn Fn() + Send + Sync>;

/// The connection thread. Events go to `events`; `waker` (if any) is called after each batch so a
/// GUI can repaint.
pub struct Connection {
    shared: Arc<Shared>,
    handle: Option<JoinHandle<()>>,
}

struct Worker {
    s: Settings,
    user: String,
    pw_hash: String,
    install_id: String,
    events: Sender<Event>,
    waker: Option<Waker>,
    shared: Arc<Shared>,
}

impl Connection {
    pub fn send(&self, line: String) {
        self.shared.out.lock().unwrap().push_back(line);
    }

    pub fn stop(&self) {
        *self.shared.halt.lock().unwrap() = true;
        self.shared.halt_cv.notify_all();
        self.shared.close();
    }

    /// Test hook / menu item: close the socket as if the network failed.
    pub fn drop_now(&self) {
        self.shared.close();
    }

    pub fn is_alive(&self) -> bool {
        self.handle.as_ref().is_some_and(|h| !h.is_finished())
    }

    pub fn denied(&self) -> bool {
        self.shared.denied.load(Ordering::SeqCst)
    }

    /// Commands waiting in the queue for the rate limit.
    pub fn queued(&self) -> usize {
        self.shared.out.lock().unwrap().len()
    }

    /// Change the send rate, at once (clamped below the server's limit).
    pub fn set_rate(&self, per_min: f64, burst: f64) {
        *self.shared.rate.lock().unwrap() = clamp_rate(per_min, burst);
    }

    /// The server logged us out because this account logged in somewhere else.
    pub fn replaced(&self) -> bool {
        self.shared.replaced.load(Ordering::SeqCst)
    }

    /// Waiting for BAR to close before logging in.
    pub fn holding(&self) -> bool {
        self.shared.holding.load(Ordering::SeqCst)
    }

    /// Log in now, without waiting for BAR to close (or for the reconnect delay).
    pub fn connect_now(&self) {
        let _g = self.shared.halt.lock().unwrap();
        self.shared.force.store(true, Ordering::SeqCst);
        self.shared.halt_cv.notify_all();
    }

    pub fn pings_sent(&self) -> usize {
        self.shared.pings_sent.load(Ordering::SeqCst)
    }
}

impl Worker {
    fn emit(&self, e: Event) {
        let _ = self.events.send(e);
        if let Some(w) = &self.waker {
            w();
        }
    }

    fn run(self) {
        let mut backoff = self.s.backoff_first;
        while !self.shared.halted() {
            if self.wait_for_bar() {
                break;
            }
            let ok_login = match self.session() {
                Ok(ok) => {
                    self.emit(Event::Dropped("connection closed".into()));
                    ok
                }
                Err((ok, e)) => {
                    self.emit(Event::Dropped(e.to_string()));
                    ok
                }
            };
            self.shared.close();
            if self.shared.halted() || self.shared.denied.load(Ordering::SeqCst) {
                break;
            }
            if self.shared.replaced.load(Ordering::SeqCst) {
                // Logging back in would log the other one out, which would log back in in turn.
                // BAR: wait for it to close, then log in. Anything else (another computer, a
                // second barchat): stay out.
                if self.s.hold.is_some_and(|h| h()) {
                    self.shared.replaced.store(false, Ordering::SeqCst);
                    continue;
                }
                break;
            }
            if ok_login {
                backoff = self.s.backoff_first;
            }
            self.emit(Event::Status(format!("reconnecting in {:.0} s", backoff.as_secs_f64())));
            if self.shared.wait_halt(backoff) {
                break;
            }
            backoff = (backoff * 2).min(self.s.backoff_max);
        }
        self.emit(Event::Stopped);
    }

    /// While `hold` says BAR is running, wait, asking again every `HOLD_EVERY`. True if halted.
    fn wait_for_bar(&self) -> bool {
        let force = self.shared.force.swap(false, Ordering::SeqCst);
        let Some(hold) = self.s.hold else { return false };
        if force {
            return false;
        }
        let mut said = false;
        while hold() {
            if !said {
                self.shared.holding.store(true, Ordering::SeqCst);
                self.emit(Event::Status("waiting for BAR to close (logging in now would log BAR out)".into()));
                said = true;
            }
            let halted = self.shared.wait_halt(HOLD_EVERY);
            if halted || self.shared.force.swap(false, Ordering::SeqCst) {
                self.shared.holding.store(false, Ordering::SeqCst);
                return halted;
            }
        }
        self.shared.holding.store(false, Ordering::SeqCst);
        false
    }

    /// One connection from connect to drop. Ok(accepted) or Err((accepted, why)).
    fn session(&self) -> Result<bool, (bool, io::Error)> {
        let mut accepted = false;
        let r = self.session_inner(&mut accepted);
        r.map(|_| accepted).map_err(|e| (accepted, e))
    }

    fn session_inner(&self, accepted: &mut bool) -> io::Result<()> {
        let s = &self.s;
        self.emit(Event::Status(format!("connecting to {}:{} ({})", s.host, s.port, s.tls.as_str())));
        let addr = (s.host.as_str(), s.port)
            .to_socket_addrs()?
            .next()
            .ok_or_else(|| io::Error::other("no address for the server"))?;
        let raw = TcpStream::connect_timeout(&addr, s.connect_timeout)?;
        raw.set_nodelay(true).ok();
        *self.shared.sock.lock().unwrap() = Some(raw.try_clone()?); // so close() always has it
        if self.shared.halted() {
            return Ok(());
        }
        let mut stream = if s.tls == TlsMode::Tls { tls_wrap(raw, s)? } else { Stream::Plain(raw) };
        let mut reader = LineReader::new();
        let greeting = reader.readline(&mut stream, s.connect_timeout);
        if !greeting.as_deref().is_some_and(|g| g.starts_with("TASSERVER")) {
            return Err(io::Error::other(format!("unexpected greeting: {greeting:?}")));
        }
        let mut greeting = greeting.unwrap();
        if s.tls == TlsMode::Stls {
            stream.write_line("STLS")?;
            let reply = reader.readline(&mut stream, s.connect_timeout);
            if !reply.as_deref().is_some_and(|r| r.starts_with("OK")) {
                return Err(io::Error::other(format!("server refused STLS: {reply:?}")));
            }
            #[allow(irrefutable_let_patterns, clippy::infallible_destructuring_match)]
            let Stream::Plain(tcp) = stream else { unreachable!() };
            stream = tls_wrap(tcp, s)?;
            reader = LineReader::new();
            // the server greets again after the upgrade
            let g = reader.readline(&mut stream, s.connect_timeout);
            if !g.as_deref().is_some_and(|g| g.starts_with("TASSERVER")) {
                return Err(io::Error::other(format!("unexpected greeting after STLS: {g:?}")));
            }
            greeting = g.unwrap();
        }
        self.emit(Event::Connected);
        if let Some(m) = parse_line(&greeting) {
            self.emit(Event::Line(m));
        }

        // drop anything queued for the previous connection: it was meant for a session that is gone
        self.shared.out.lock().unwrap().clear();
        let name = self.shared.client_name.lock().unwrap().clone();
        let login = cmd_login(&self.user, &self.pw_hash, &name, &self.install_id).map_err(io::Error::other)?;
        stream.write_line(&login)?;

        let mut tokens = self.shared.rate.lock().unwrap().1;
        let mut last_fill = Instant::now();
        let mut last_send = Instant::now();
        let mut last_recv = Instant::now();
        while !self.shared.halted() {
            let now = Instant::now();
            // receive
            let lines = reader.lines(&mut stream, Duration::from_millis(100));
            if !lines.is_empty() {
                last_recv = Instant::now();
                for line in lines {
                    let Some(m) = parse_line(&line) else { continue };
                    match m.cmd.as_str() {
                        "ACCEPTED" => *accepted = true,
                        "DENIED" | "AGREEMENTEND" => self.shared.denied.store(true, Ordering::SeqCst),
                        // teiserver's word to the session it drops when the account logs in elsewhere
                        "s.system.disconnect" if m.args.trim() == "Logged out" => self.shared.replaced.store(true, Ordering::SeqCst),
                        _ => {}
                    }
                    let _ = self.events.send(Event::Line(m));
                }
                if let Some(w) = &self.waker {
                    w();
                }
            }
            if reader.closed {
                return Ok(());
            }
            if self.shared.denied.load(Ordering::SeqCst) {
                self.shared.close();
                return Ok(());
            }
            // send, rate limited
            let (per_min, burst) = *self.shared.rate.lock().unwrap();
            tokens = (tokens + now.duration_since(last_fill).as_secs_f64() * per_min / 60.0).min(burst);
            last_fill = now;
            while tokens >= 1.0 {
                let Some(line) = self.shared.out.lock().unwrap().pop_front() else { break };
                stream.write_line(&line)?;
                tokens -= 1.0;
                last_send = Instant::now();
            }
            // keepalive
            if last_send.elapsed() >= s.ping_every && tokens >= 1.0 {
                stream.write_line("PING")?;
                self.shared.pings_sent.fetch_add(1, Ordering::SeqCst);
                tokens -= 1.0;
                last_send = Instant::now();
            }
            if last_recv.elapsed() > s.dead_after {
                return Err(io::Error::other(format!("no reply from the server for {:.0} s", s.dead_after.as_secs_f64())));
            }
        }
        Ok(())
    }
}

// ------------------------------------------------------------------ session

/// A login session: the connection thread plus the ChatState it feeds. Headless; the GUI and
/// the tests both drive it through `pump()`.
pub struct Session {
    pub settings: Settings,
    pub state: ChatState,
    pub status: String,
    pub conn: Connection,
    events: Receiver<Event>,
    pending: Option<(Worker, Sender<Event>)>,
    /// see with_fallback; taken when used
    fallback: Option<String>,
}

impl Session {
    pub fn new(settings: Settings, user: &str, pw_hash: &str, install_id: &str) -> Session {
        Session::with_client(settings, user, pw_hash, install_id, CLIENT_NAME, None)
    }

    pub fn with_client(
        settings: Settings,
        user: &str,
        pw_hash: &str,
        install_id: &str,
        client_name: &str,
        waker: Option<Waker>,
    ) -> Session {
        let (tx, rx) = channel();
        let shared = Arc::new(Shared {
            out: Mutex::new(VecDeque::new()),
            halt: Mutex::new(false),
            halt_cv: Condvar::new(),
            sock: Mutex::new(None),
            denied: AtomicBool::new(false),
            replaced: AtomicBool::new(false),
            holding: AtomicBool::new(false),
            force: AtomicBool::new(false),
            pings_sent: AtomicUsize::new(0),
            rate: Mutex::new((SEND_PER_MIN, SEND_BURST)),
            client_name: Mutex::new(client_name.to_string()),
        });
        let worker = Worker {
            s: settings.clone(),
            user: user.to_string(),
            pw_hash: pw_hash.to_string(),
            install_id: install_id.to_string(),
            events: tx.clone(),
            waker,
            shared: shared.clone(),
        };
        Session {
            settings,
            state: ChatState::new(),
            status: "idle".into(),
            conn: Connection { shared, handle: None },
            events: rx,
            pending: Some((worker, tx)),
            fallback: None,
        }
    }

    /// If the first login shows other players without their status (the server does not list
    /// this lobby name), log in again at once as `name`, and keep it for the rest of the session.
    pub fn with_fallback(mut self, name: &str) -> Session {
        self.fallback = Some(name.to_string());
        self
    }

    /// The lobby name the next LOGIN sends.
    pub fn client_name(&self) -> String {
        self.conn.shared.client_name.lock().unwrap().clone()
    }

    pub fn start(&mut self) {
        if let Some((worker, _tx)) = self.pending.take() {
            let h = std::thread::Builder::new().name("barchat-conn".into()).spawn(move || worker.run()).expect("thread");
            self.conn.handle = Some(h);
        }
    }

    pub fn stop(&self) {
        self.conn.stop();
    }

    pub fn send(&self, line: impl Into<String>) {
        self.conn.send(line.into());
    }

    pub fn send_all(&self, lines: Vec<String>) {
        for l in lines {
            self.conn.send(l);
        }
    }

    // -------------------------------------------------- user actions
    pub fn join(&self, channel: &str) -> Result<(), String> {
        self.send(cmd_join(channel)?);
        Ok(())
    }

    pub fn leave(&mut self, channel: &str) -> Result<(), String> {
        let c = channel.trim_start_matches('#').to_string();
        let line = cmd_leave(&c)?;
        self.state.wanted.retain(|w| *w != c);
        self.send(line);
        Ok(())
    }

    pub fn say(&self, channel: &str, text: &str) -> Result<(), String> {
        match text.strip_prefix("/me ") {
            Some(action) => self.send_all(cmd_sayex(channel, action)?),
            None => self.send_all(cmd_say(channel, text)?),
        }
        Ok(())
    }

    pub fn pm(&mut self, user: &str, text: &str) -> Result<(), String> {
        let lines = cmd_sayprivate(user, text)?;
        self.state.pm_lines(user);
        self.send_all(lines);
        Ok(())
    }

    pub fn friend(&mut self, verb: &str, user: &str) -> Result<(), String> {
        self.send(cmd_friend(verb, user)?);
        if verb == "ACCEPTFRIENDREQUEST" || verb == "DECLINEFRIENDREQUEST" {
            self.state.requests.remove(user);
        }
        Ok(())
    }

    /// Our own away flag (MYSTATUS bit 1; the server keeps the other bits it owns).
    pub fn set_away(&mut self, away: bool) {
        self.state.my_away = away;
        self.send(format!("MYSTATUS {}", if away { 2 } else { 0 }));
    }

    /// Apply what the connection received. Returns the views that changed.
    pub fn pump(&mut self) -> Changed {
        let mut changed = Changed::new();
        for _ in 0..500 {
            let Ok(ev) = self.events.try_recv() else { break };
            match ev {
                Event::Line(m) => {
                    changed.extend(self.state.apply(&m));
                    if m.cmd == "LOGININFOEND" && !self.fall_back() {
                        self.after_login();
                    }
                }
                Event::Status(s) => {
                    self.status = s;
                    changed.insert("status".into());
                }
                Event::Connected => {
                    self.status = "connected, logging in".into();
                    changed.insert("status".into());
                }
                Event::Dropped(why) => {
                    if self.state.logged_in || !self.state.channels.is_empty() {
                        self.state.connection_lost();
                    }
                    self.state.sys(&format!("disconnected: {why}"));
                    self.state.flood_note(&why);
                    self.status = "disconnected".into();
                    for k in ["status", "server", "users", "joined"] {
                        changed.insert(k.into());
                    }
                }
                Event::Stopped => {
                    self.status = if self.state.denied.is_some() {
                        "login denied".into()
                    } else if self.conn.replaced() {
                        "logged in elsewhere".into()
                    } else {
                        "offline".into()
                    };
                    changed.insert("status".into());
                }
            }
        }
        changed
    }

    /// At LOGININFOEND: teiserver sends a listed lobby every online player's status before it
    /// (do_login_accepted), an unlisted one only bots' and moderators'. One player left without a
    /// status means this name is not listed: switch to the fallback name and log in again now.
    /// True if it did.
    fn fall_back(&mut self) -> bool {
        let me = self.state.me.clone().unwrap_or_default();
        if self.fallback.is_none() || !self.state.users.values().any(|u| u.name != me && !u.status_known) {
            return false;
        }
        let name = self.fallback.take().unwrap();
        let was = std::mem::replace(&mut *self.conn.shared.client_name.lock().unwrap(), name.clone());
        self.state.sys(&format!(
            "the server sends players' statuses only to the lobbies it lists, and it does not list \"{was}\" yet: logging in again as \"{name}\""
        ));
        self.conn.connect_now();
        self.conn.drop_now();
        true
    }

    fn after_login(&mut self) {
        self.status = format!("online as {}", self.state.me.clone().unwrap_or_default());
        self.send_all(vec!["FRIENDLIST".into(), "FRIENDREQUESTLIST".into(), "CHANNELS".into()]);
        if self.state.my_away {
            self.send("MYSTATUS 2");
        }
        for c in self.state.wanted.clone() {
            // rejoin after a reconnect
            if let Ok(l) = cmd_join(&c) {
                self.send(l);
            }
        }
    }

    /// Headless helper (tests, self-test): pump until predicate(state) is true.
    pub fn wait_for(&mut self, timeout: Duration, mut predicate: impl FnMut(&ChatState) -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            self.pump();
            if predicate(&self.state) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        self.pump();
        predicate(&self.state)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.conn.stop();
    }
}
