//! One barchat at a time. The first copy listens on a loopback port; a second copy started later
//! connects to it, asks it to show its window, and ends. Two copies would log the same account in
//! twice, and the server answers that by dropping one connection after the other.
//!
//! The port only ever accepts connections from this computer (127.0.0.1). A program other than
//! barchat holding the port is told apart by the answer: barchat replies "barchat", anything else
//! means "not us", and this copy runs without the guard.

use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// A fixed loopback port in the dynamic range, so every copy finds the first one.
const PORT: u16 = 47_813;
const HELLO: &str = "barchat";

static SHOW: AtomicBool = AtomicBool::new(false);
type Wake = Box<dyn Fn() + Send>;
static WAKE: OnceLock<Mutex<Option<Wake>>> = OnceLock::new();

fn wake_slot() -> &'static Mutex<Option<Wake>> {
    WAKE.get_or_init(|| Mutex::new(None))
}

/// True: this is the only copy, go on. False: another copy runs and was asked to show itself.
pub fn claim() -> bool {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, PORT));
    match TcpListener::bind(addr) {
        Ok(listener) => {
            std::thread::spawn(move || serve(listener));
            true
        }
        Err(_) => !ask_to_show(addr),
    }
}

fn serve(listener: TcpListener) {
    for stream in listener.incoming().flatten() {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let mut line = String::new();
        let mut r = BufReader::new(&stream);
        if r.read_line(&mut line).is_ok() && line.trim() == "show" {
            let _ = (&stream).write_all(format!("{HELLO}\n").as_bytes());
            SHOW.store(true, Ordering::SeqCst);
            if let Some(w) = wake_slot().lock().unwrap().as_ref() {
                w();
            }
        }
    }
}

/// True when a barchat answered.
fn ask_to_show(addr: SocketAddr) -> bool {
    let Ok(mut s) = TcpStream::connect_timeout(&addr, Duration::from_secs(2)) else { return false };
    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
    if s.write_all(b"show\n").is_err() {
        return false;
    }
    let mut line = String::new();
    BufReader::new(&s).read_line(&mut line).is_ok() && line.trim() == HELLO
}

/// The window's repaint, so a request to show is seen at once even while the window sleeps.
pub fn on_show(wake: impl Fn() + Send + 'static) {
    *wake_slot().lock().unwrap() = Some(Box::new(wake));
}

/// A second copy asked us to show the window (cleared by reading).
pub fn take_show() -> bool {
    SHOW.swap(false, Ordering::SeqCst)
}
