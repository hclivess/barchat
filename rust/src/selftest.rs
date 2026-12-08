//! The self-test the release builds run on themselves (`BARCHAT_SELFTEST=127.0.0.1:<port>`), against
//! the local fake server (`python tests/fake_server.py --port <port>`) and never anything else:
//! alice logs in through the real interface (driven by a bare egui Context, no window, no tray,
//! nothing shown on the desktop), joins #main, bob says something there and sends her a private
//! message, she answers. Exit code 0 when all of it worked.

use crate::client::{Session, Settings};
use crate::gui::{App, Hooks};
use crate::protocol::password_hash;
use crate::store::Store;
use eframe::egui;
use std::net::IpAddr;
use std::time::{Duration, Instant};

/// Print where a GUI-subsystem program can be heard: stderr (redirected by CI and the tests).
pub fn report(msg: &str) {
    eprintln!("{msg}");
}

fn loopback(target: &str) -> Result<(String, u16), String> {
    let (host, port) = target.rsplit_once(':').ok_or("BARCHAT_SELFTEST must be host:port")?;
    let port: u16 = port.parse().map_err(|_| "bad port")?;
    let host = host.trim_start_matches('[').trim_end_matches(']').to_string();
    // no name lookups: an address on this machine, or "localhost"
    let ok = host.eq_ignore_ascii_case("localhost") || host.parse::<IpAddr>().is_ok_and(|a| a.is_loopback());
    if !ok {
        return Err(format!("refusing {target}: the self-test only talks to a server on this machine"));
    }
    Ok((host, port))
}

fn frame(ctx: &egui::Context, app: &mut App) {
    let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
        let c = ui.ctx().clone();
        app.tick(&c);
        app.draw(ui);
    });
    // nothing renders here: drop the texture uploads on purpose
    out.textures_delta.clear();
}

fn until(ctx: &egui::Context, app: &mut App, what: &str, secs: u64, mut ok: impl FnMut(&App) -> bool) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline {
        frame(ctx, app);
        if ok(app) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Err(format!("timed out waiting for: {what}"))
}

pub fn run(target: &str) -> Result<(), String> {
    let (host, port) = loopback(target)?;
    let dir = std::env::temp_dir().join(format!("barchat-selftest-{}", uuid::Uuid::new_v4().simple()));
    let result = run_in(&host, port, Store::at(&dir));
    let _ = std::fs::remove_dir_all(&dir);
    if result.is_ok() {
        report("self-test passed");
    }
    result
}

fn run_in(host: &str, port: u16, store: Store) -> Result<(), String> {
    let ctx = egui::Context::default();
    let mut app = App::new(store, Hooks { desktop: false });
    frame(&ctx, &mut app);
    app.fill_login("alice", "alice", host, port, false);
    app.submit_login(&ctx);
    until(&ctx, &mut app, "alice logged in", 10, |a| a.session().is_some_and(|s| s.state.login_done))?;
    app.send_to("server", "JOIN main");
    until(&ctx, &mut app, "#main open", 10, |a| a.tabs().iter().any(|t| t == "#main"))?;

    let fast = Settings { host: host.into(), port, ..Settings::default() };
    let mut bob = Session::new(fast, "bob", &password_hash("bob"), "barchat-selftest-bob");
    bob.start();
    if !bob.wait_for(Duration::from_secs(10), |s| s.login_done) {
        return Err("bob could not log in".into());
    }
    bob.join("main")?;
    if !bob.wait_for(Duration::from_secs(10), |s| s.channels.contains_key("main")) {
        return Err("bob could not join #main".into());
    }
    bob.say("main", "hello alice, self-test here")?;
    until(&ctx, &mut app, "bob's line in #main", 10, |a| {
        a.session().is_some_and(|s| s.state.channels.get("main").is_some_and(|c| c.lines.iter().any(|l| l.who == "bob" && l.text.contains("self-test"))))
    })?;
    bob.pm("alice", "a private hello")?;
    until(&ctx, &mut app, "the private message tab", 10, |a| a.tabs().iter().any(|t| t == "@bob"))?;
    app.send_to("@bob", "hello bob");
    if !bob.wait_for(Duration::from_secs(10), |s| s.pms.get("alice").is_some_and(|v| v.iter().any(|l| l.text == "hello bob"))) {
        return Err("bob did not get alice's answer".into());
    }
    app.send_to("#main", "/me waves");
    if !bob.wait_for(Duration::from_secs(10), |s| s.channels.get("main").is_some_and(|c| c.lines.iter().any(|l| l.who == "alice" && l.text == "waves"))) {
        return Err("bob did not see alice's /me".into());
    }
    // /help stays here; $help goes privately to the Coordinator, never into the channel
    app.send_to("#main", "/help");
    app.send_to("#main", "$help");
    until(&ctx, &mut app, "the Coordinator's tab", 10, |a| a.tabs().iter().any(|t| t == "@Coordinator"))?;
    let helped = app.session().is_some_and(|s| s.state.channels["main"].lines.iter().any(|l| l.text.starts_with("barchat commands")));
    if !helped {
        return Err("/help showed nothing".into());
    }
    app.send_to("#main", "after the commands");
    if !bob.wait_for(Duration::from_secs(10), |s| s.channels["main"].lines.iter().any(|l| l.text == "after the commands")) {
        return Err("bob did not see alice's line".into());
    }
    if bob.state.channels["main"].lines.iter().any(|l| l.text.contains("help")) {
        return Err("a command reached the channel".into());
    }
    bob.stop();
    app.logout("");
    frame(&ctx, &mut app);
    if !app.is_login_screen() {
        return Err("log out did not return to the login screen".into());
    }
    Ok(())
}
