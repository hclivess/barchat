//! Records the README's demo: the real interface, logged in to the local fake server
//! (tests/fake_server.py) as the demo user alice, with bob and carol talking to her.
//! No real account, no real server: the address must be this machine.
//!
//!     python tests/fake_server.py --port 18320
//!     cargo run --release --example record_demo -- 18320 <frames dir>
//!     python tools/make_gif.py <frames dir>
//!
//! Each frame is the window's own framebuffer (ViewportCommand::Screenshot), so nothing else on
//! the desktop can end up in the picture.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use barchat::client::{Session, Settings, TlsMode};
use barchat::gui::{App, Hooks};
use barchat::protocol::password_hash;
use barchat::store::Store;
use eframe::egui;

type Frames = Vec<(f64, Arc<egui::ColorImage>)>;
type Step = Box<dyn FnMut(&mut Demo, &egui::Context)>;

struct Demo {
    app: App,
    port: u16,
    others: Vec<Session>,
}

impl Demo {
    fn other(&mut self, name: &str) -> &mut Session {
        let i = if name == "bob" { 0 } else { 1 };
        &mut self.others[i]
    }
}

struct Recorder {
    demo: Demo,
    steps: Vec<(f64, Step)>,
    start: Instant,
    last_shot: f64,
    every: f64,
    end: f64,
    frames: Arc<Mutex<Frames>>,
    out: PathBuf,
    done: bool,
}

/// Type `text` one character at a time from `at`, `per` seconds a character, through `put`.
fn typing(steps: &mut Vec<(f64, Step)>, at: f64, per: f64, text: &str, put: impl Fn(&mut Demo, &str) + Clone + 'static) -> f64 {
    let chars: Vec<char> = text.chars().collect();
    for n in 1..=chars.len() {
        let part: String = chars[..n].iter().collect();
        let put = put.clone();
        steps.push((at + per * n as f64, Box::new(move |d, _| put(d, &part))));
    }
    at + per * chars.len() as f64
}

fn session(port: u16, user: &str) -> Session {
    let settings = Settings { host: "127.0.0.1".into(), port, tls: TlsMode::None, ..Default::default() };
    let mut s = Session::new(settings, user, &password_hash(user), &format!("barchat-demo-{user}"));
    s.start();
    s
}

fn script() -> Vec<(f64, Step)> {
    let mut st: Vec<(f64, Step)> = Vec::new();
    // the others are already around
    st.push((0.0, Box::new(|d, _| {
        let port = d.port;
        d.others.push(session(port, "bob"));
        d.others.push(session(port, "carol"));
    })));
    st.push((0.6, Box::new(|d, _| {
        for s in &d.others {
            let _ = s.join("main");
        }
    })));
    // alice logs in
    let t = typing(&mut st, 0.8, 0.09, "alice", |d, u| {
        let port = d.port;
        d.app.fill_login(u, "", "127.0.0.1", port, false)
    });
    let t = typing(&mut st, t + 0.3, 0.09, "alice", |d, p| {
        let port = d.port;
        d.app.fill_login("alice", p, "127.0.0.1", port, false)
    });
    st.push((t + 0.5, Box::new(|d, ctx| d.app.submit_login(ctx))));
    // joins #main from the server tab
    let t = typing(&mut st, t + 1.6, 0.07, "JOIN main", |d, x| d.app.set_input("server", x));
    st.push((t + 0.3, Box::new(|d, _| {
        d.app.set_input("server", "");
        d.app.send_to("server", "JOIN main");
    })));
    st.push((t + 0.9, Box::new(|d, _| d.app.open_tab("#main"))));
    let t = t + 1.4;
    st.push((t, Box::new(|d, _| {
        let _ = d.other("bob").say("main", "anyone up for a 1v1 on Supreme Isthmus?");
    })));
    st.push((t + 1.4, Box::new(|d, _| {
        let _ = d.other("carol").say("main", "alice, the new balance patch is out, have a look");
    })));
    st.push((t + 2.0, Box::new(|d, _| {
        let _ = d.other("carol").friend("FRIENDREQUEST", "alice");
    })));
    let t = typing(&mut st, t + 2.6, 0.06, "sure bob, give me five minutes", |d, x| d.app.set_input("#main", x));
    st.push((t + 0.3, Box::new(|d, _| {
        d.app.set_input("#main", "");
        d.app.send_to("#main", "sure bob, give me five minutes");
    })));
    let t = typing(&mut st, t + 1.0, 0.06, "/me grabs a coffee", |d, x| d.app.set_input("#main", x));
    st.push((t + 0.3, Box::new(|d, _| {
        d.app.set_input("#main", "");
        d.app.send_to("#main", "/me grabs a coffee");
    })));
    let t = t + 1.4;
    st.push((t, Box::new(|d, _| {
        let _ = d.other("bob").pm("alice", "gl hf, I'll host the room");
    })));
    st.push((t + 1.4, Box::new(|d, _| d.app.open_tab("@bob"))));
    let t = typing(&mut st, t + 2.0, 0.06, "thanks, you too", |d, x| d.app.set_input("@bob", x));
    st.push((t + 0.3, Box::new(|d, _| {
        d.app.set_input("@bob", "");
        d.app.send_to("@bob", "thanks, you too");
    })));
    // carol's friend request, accepted
    st.push((t + 1.4, Box::new(|d, _| {
        if let Some(s) = d.app.session_mut() {
            let _ = s.friend("ACCEPTFRIENDREQUEST", "carol");
        }
    })));
    st.push((t + 2.4, Box::new(|d, _| d.app.set_away(true))));
    st.push((t + 4.0, Box::new(|_, _| {})));
    st
}

impl eframe::App for Recorder {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let now = self.start.elapsed().as_secs_f64();
        let mut i = 0;
        while i < self.steps.len() {
            if self.steps[i].0 <= now {
                let (_, mut step) = self.steps.remove(i);
                step(&mut self.demo, &ctx);
            } else {
                i += 1;
            }
        }
        for s in &mut self.demo.others {
            s.pump();
        }
        self.demo.app.draw(ui);
        if now - self.last_shot >= self.every && !self.done {
            self.last_shot = now;
            let (frames, start) = (self.frames.clone(), self.start);
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |img| {
                frames.lock().expect("frames").push((start.elapsed().as_secs_f64(), img));
            })));
        }
        if now >= self.end && !self.done {
            self.done = true;
            save(&self.frames.lock().expect("frames"), &self.out);
            for s in &self.demo.others {
                s.stop();
            }
            if let Some(s) = self.demo.app.session() {
                s.stop();
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        ctx.request_repaint_after(Duration::from_millis(15));
    }
}

fn save(frames: &[(f64, Arc<egui::ColorImage>)], out: &PathBuf) {
    std::fs::create_dir_all(out).expect("frames dir");
    let mut index = String::new();
    for (n, (t, img)) in frames.iter().enumerate() {
        let name = format!("f{n:04}.png");
        let file = std::fs::File::create(out.join(&name)).expect("frame file");
        let mut enc = png::Encoder::new(std::io::BufWriter::new(file), img.resolution()[0] as u32, img.resolution()[1] as u32);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut w = enc.write_header().expect("png header");
        w.write_image_data(img.as_raw()).expect("png data");
        index.push_str(&format!("{name} {t:.3}\n"));
    }
    std::fs::write(out.join("frames.txt"), index).expect("frames index");
    eprintln!("{} frames in {}", frames.len(), out.display());
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let port: u16 = args.get(1).and_then(|p| p.parse().ok()).expect("usage: record_demo <fake server port> <frames dir>");
    let out = PathBuf::from(args.get(2).expect("usage: record_demo <fake server port> <frames dir>"));
    let home = std::env::temp_dir().join(format!("barchat-demo-{}", std::process::id()));
    let store = Store::at(home.clone());
    let steps = script();
    let end = steps.iter().map(|s| s.0).fold(0.0, f64::max);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_title("barchat").with_inner_size([880.0, 540.0]).with_resizable(false),
        ..Default::default()
    };
    eframe::run_native(
        "barchat-demo",
        options,
        Box::new(move |_cc| {
            let app = App::new(store, Hooks { desktop: false });
            Ok(Box::new(Recorder {
                demo: Demo { app, port, others: Vec::new() },
                steps,
                start: Instant::now(),
                last_shot: -1.0,
                every: 0.1,
                end,
                frames: Arc::new(Mutex::new(Vec::new())),
                out,
                done: false,
            }))
        }),
    )
    .expect("window");
    let _ = std::fs::remove_dir_all(home);
}
