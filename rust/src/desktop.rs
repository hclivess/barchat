//! The desktop around the window: the tray icon with its menu, notifications and sounds.
//! Windows and macOS use `tray-icon`; Linux uses `ksni` (StatusNotifierItem over D-Bus, pure Rust).
//! Notifications: Windows toasts and Linux D-Bus notifications through `notify-rust`, macOS through
//! `osascript` (text passed as arguments, never spliced into the script). Sounds are bundled WAVs
//! (tools/make_sounds.py), played with PlaySound on Windows, `afplay` on macOS, `paplay`/`aplay` on Linux.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presence {
    Online,
    Away,
    Offline,
}

impl Presence {
    pub fn label(&self) -> &'static str {
        match self {
            Presence::Online => "online",
            Presence::Away => "away",
            Presence::Offline => "offline",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    Show,
    Online,
    Away,
    ToggleMute,
    Logout,
    Quit,
}

/// One sound per kind of notification (tools/make_sounds.py makes them).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sound {
    /// a private message
    Pm,
    /// your name said in a channel
    Mention,
    /// someone asked to be your friend
    FriendRequest,
    /// a friend logged in
    FriendOnline,
    /// a friend went offline
    FriendOffline,
    /// a friend started playing
    FriendPlaying,
    /// any other change of a friend's status (battle room, away, back, finished playing)
    FriendStatus,
}

impl Sound {
    pub const ALL: [Sound; 7] = [
        Sound::Pm,
        Sound::Mention,
        Sound::FriendRequest,
        Sound::FriendOnline,
        Sound::FriendOffline,
        Sound::FriendPlaying,
        Sound::FriendStatus,
    ];

    /// The sound of a friend's status change, from its line (state::presence_change).
    pub fn for_status(what: &str) -> Sound {
        match what {
            "logged in" => Sound::FriendOnline,
            "went offline" => Sound::FriendOffline,
            "started playing" => Sound::FriendPlaying,
            _ => Sound::FriendStatus,
        }
    }

    #[cfg_attr(windows, allow(dead_code))] // Windows plays from memory
    fn file(self) -> &'static str {
        match self {
            Sound::Pm => "pm.wav",
            Sound::Mention => "mention.wav",
            Sound::FriendRequest => "friend_request.wav",
            Sound::FriendOnline => "friend_online.wav",
            Sound::FriendOffline => "friend_offline.wav",
            Sound::FriendPlaying => "friend_playing.wav",
            Sound::FriendStatus => "friend_status.wav",
        }
    }

    /// how long it plays, from its WAV header (16-bit mono)
    pub fn length(self) -> std::time::Duration {
        let d = wav(self);
        let rate = u32::from_le_bytes([d[24], d[25], d[26], d[27]]).max(1);
        std::time::Duration::from_secs_f64(d.len().saturating_sub(44) as f64 / 2.0 / rate as f64)
    }
}

/// Every sound once, one after the other (Options > Play the sounds).
pub fn play_all() {
    std::thread::spawn(|| {
        for s in Sound::ALL {
            play(s);
            std::thread::sleep(s.length() + std::time::Duration::from_millis(250));
        }
    });
}

// ------------------------------------------------------------------ the icon

/// The app icon, 512 px, made by tools/make_icon.py (the house style: a rounded tile in a blue
/// gradient with a white stroke glyph, here a speech bubble).
pub const ICON_PNG: &[u8] = include_bytes!("../../icon.png");

fn icon_512() -> &'static [u8] {
    static ICON: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    ICON.get_or_init(|| {
        let decoder = png::Decoder::new(std::io::Cursor::new(ICON_PNG));
        let mut reader = decoder.read_info().expect("bundled icon.png");
        let mut buf = vec![0; reader.output_buffer_size().expect("icon size")];
        let info = reader.next_frame(&mut buf).expect("bundled icon.png");
        assert!(info.color_type == png::ColorType::Rgba && info.width == 512 && info.height == 512);
        buf.truncate(info.buffer_size());
        buf
    })
}

/// The app icon at `size` (a divisor of 512) x `size`, RGBA, with an optional presence dot in the
/// lower right corner (the tray).
pub fn icon_rgba(size: u32, dot: Option<Presence>) -> Vec<u8> {
    let src = icon_512();
    let k = (512 / size.clamp(1, 512)) as usize;
    let size = (512 / k) as u32;
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size as usize {
        for x in 0..size as usize {
            // average premultiplied colour over the k x k block
            let mut acc = [0u32; 4];
            for yy in 0..k {
                for xx in 0..k {
                    let i = ((y * k + yy) * 512 + (x * k + xx)) * 4;
                    let a = src[i + 3] as u32;
                    acc[0] += src[i] as u32 * a;
                    acc[1] += src[i + 1] as u32 * a;
                    acc[2] += src[i + 2] as u32 * a;
                    acc[3] += a;
                }
            }
            match (acc[0].checked_div(acc[3]), acc[1].checked_div(acc[3]), acc[2].checked_div(acc[3])) {
                (Some(r), Some(g), Some(b)) => out.extend_from_slice(&[r as u8, g as u8, b as u8, (acc[3] / (k * k) as u32) as u8]),
                _ => out.extend_from_slice(&[0, 0, 0, 0]),
            }
        }
    }
    let Some(p) = dot else { return out };
    let color = match p {
        Presence::Online => [0x2f, 0xb3, 0x4a],
        Presence::Away => [0xe0, 0xa8, 0x00],
        Presence::Offline => [0x9a, 0x9a, 0x9a],
    };
    let s = size as f32;
    let (cx, cy, r_in, r_out) = (s * 0.76, s * 0.76, s * 0.17, s * 0.23);
    for y in 0..size {
        for x in 0..size {
            // 4x4 coverage for a smooth edge
            let (mut ring, mut fill) = (0u32, 0u32);
            for sy in 0..4 {
                for sx in 0..4 {
                    let px = x as f32 + (sx as f32 + 0.5) / 4.0;
                    let py = y as f32 + (sy as f32 + 0.5) / 4.0;
                    let d = ((px - cx).powi(2) + (py - cy).powi(2)).sqrt();
                    if d <= r_in {
                        fill += 1;
                    } else if d <= r_out {
                        ring += 1;
                    }
                }
            }
            if fill + ring == 0 {
                continue;
            }
            let i = ((y * size + x) * 4) as usize;
            let cov = (fill + ring) as f32 / 16.0;
            let top = [
                (color[0] as u32 * fill + 255 * ring) as f32 / (fill + ring) as f32,
                (color[1] as u32 * fill + 255 * ring) as f32 / (fill + ring) as f32,
                (color[2] as u32 * fill + 255 * ring) as f32 / (fill + ring) as f32,
            ];
            let under_a = out[i + 3] as f32 / 255.0;
            let a = cov + under_a * (1.0 - cov);
            for c in 0..3 {
                let v = (top[c] * cov + out[i + c] as f32 * under_a * (1.0 - cov)) / a.max(1e-6);
                out[i + c] = v.round().clamp(0.0, 255.0) as u8;
            }
            out[i + 3] = (a * 255.0).round() as u8;
        }
    }
    out
}

// ------------------------------------------------------------------ notifications

/// Web addresses in a text ("see https://x.y/z." -> "https://x.y/z"), in order, each once.
pub fn urls(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for w in text.split_whitespace() {
        let Some(i) = w.find("http://").or_else(|| w.find("https://")) else { continue };
        let u = w[i..].trim_end_matches(|c: char| ".,;:!?)]}>'\"".contains(c)).to_string();
        if u.len() > "https://".len() && !out.contains(&u) {
            out.push(u);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{wav, Sound};

    #[test]
    fn every_notification_has_its_own_sound() {
        let mut seen = std::collections::HashSet::new();
        for s in Sound::ALL {
            assert!(seen.insert(wav(s)), "{s:?} shares a sound");
            assert!(s.length() > std::time::Duration::from_millis(100), "{s:?} is silent");
        }
        assert_eq!(Sound::for_status("logged in"), Sound::FriendOnline);
        assert_eq!(Sound::for_status("went offline"), Sound::FriendOffline);
        assert_eq!(Sound::for_status("started playing"), Sound::FriendPlaying);
        assert_eq!(Sound::for_status("is away"), Sound::FriendStatus);
    }

    #[test]
    fn only_bars_own_engine_counts() {
        assert!(super::is_bar("spring.exe") && super::is_bar("SPRING.EXE") && super::is_bar("spring"));
        assert!(!super::is_bar("spring-headless.exe") && !super::is_bar("spring-dedicated") && !super::is_bar("springfield.exe"));
    }

    #[test]
    fn urls_found_in_text() {
        assert_eq!(super::urls("see https://x.y/z. and (http://a.b) and https://x.y/z"), ["https://x.y/z", "http://a.b"]);
        assert!(super::urls("no links, https:// alone").is_empty());
    }
}

/// Open a web address in the default browser. Only http(s) addresses, so a link in a chat line
/// can't start a program or open a file.
pub fn open_url(url: &str) {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return;
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
        let (verb, file) = (wide("open"), wide(url));
        // SAFETY: NUL-terminated wide strings that live for the call; SW_SHOWNORMAL = 1.
        unsafe {
            ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), file.as_ptr(), std::ptr::null(), std::ptr::null(), 1);
        }
    }
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(url).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = std::process::Command::new("xdg-open").arg(url).spawn();
}

/// BAR's engine (the lobby and the game both run in it). A headless or dedicated engine never
/// logs in to the lobby server, so only this name counts.
pub fn is_bar(process: &str) -> bool {
    process.eq_ignore_ascii_case("spring.exe") || process == "spring"
}

/// Is BAR running on this computer? Its lobby logs in to the same account, and the server allows
/// one login per account, so barchat waits while it runs (one process list per call).
#[cfg(windows)]
pub fn bar_running() -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
    };
    // SAFETY: a snapshot handle checked before use and closed once; the entry is plain data whose
    // size field is set as the API asks.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return false;
        }
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut found = false;
        let mut more = Process32FirstW(snap, &mut e) != 0;
        while more {
            let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            if is_bar(&String::from_utf16_lossy(&e.szExeFile[..n])) {
                found = true;
                break;
            }
            more = Process32NextW(snap, &mut e) != 0;
        }
        CloseHandle(snap);
        found
    }
}

#[cfg(target_os = "linux")]
pub fn bar_running() -> bool {
    let Ok(dir) = std::fs::read_dir("/proc") else { return false };
    dir.flatten().any(|d| std::fs::read_to_string(d.path().join("comm")).is_ok_and(|c| is_bar(c.trim())))
}

#[cfg(target_os = "macos")]
pub fn bar_running() -> bool {
    std::process::Command::new("pgrep")
        .args(["-x", "spring"])
        .stdout(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub fn bar_running() -> bool {
    false
}

/// Show a desktop notification. Never blocks the caller.
pub fn notify(title: &str, body: &str) {
    let (title, body) = (title.to_string(), body.chars().take(240).collect::<String>());
    std::thread::spawn(move || notify_blocking(&title, &body));
}

#[cfg(any(windows, target_os = "linux"))]
fn notify_blocking(title: &str, body: &str) {
    let mut n = notify_rust::Notification::new();
    n.appname("barchat").summary(title).body(body);
    // without our own app id, notify-rust sends Windows toasts as PowerShell (its name and icon on every toast)
    #[cfg(windows)]
    n.app_id(APP_ID);
    let _ = n.show();
}

/// Our AppUserModelID: the taskbar groups our windows under it, and toasts carry its name and icon.
#[cfg(windows)]
pub const APP_ID: &str = "hclivess.barchat";

/// Windows shows a toast from an unpackaged program under its own name only when the app id is registered for
/// the user: `HKCU\Software\Classes\AppUserModelId\<id>` with `DisplayName` and `IconUri` (a file path, so the
/// icon is written into the settings folder). Done at every start, so a moved settings folder follows.
#[cfg(windows)]
pub fn register_app_id(dir: &std::path::Path) {
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
    };
    let icon = dir.join("icon.png");
    if std::fs::read(&icon).ok().as_deref() != Some(ICON_PNG) {
        let _ = std::fs::create_dir_all(dir);
        let _ = std::fs::write(&icon, ICON_PNG);
    }
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let key = wide(&format!("Software\\Classes\\AppUserModelId\\{APP_ID}"));
    let mut h: HKEY = std::ptr::null_mut();
    // SAFETY: NUL-terminated wide strings that outlive each call; the key is closed before returning.
    unsafe {
        let made = RegCreateKeyExW(HKEY_CURRENT_USER, key.as_ptr(), 0, std::ptr::null(), REG_OPTION_NON_VOLATILE, KEY_SET_VALUE,
            std::ptr::null(), &mut h, std::ptr::null_mut());
        if made != 0 {
            return;
        }
        for (name, value) in [("DisplayName", "barchat".to_string()), ("IconUri", icon.to_string_lossy().into_owned())] {
            let (n, v) = (wide(name), wide(&value));
            RegSetValueExW(h, n.as_ptr(), 0, REG_SZ, v.as_ptr().cast(), (v.len() * 2) as u32);
        }
        RegCloseKey(h);
    }
}

#[cfg(target_os = "macos")]
fn notify_blocking(title: &str, body: &str) {
    let _ = std::process::Command::new("osascript")
        .args(["-e", "on run argv", "-e", "display notification (item 1 of argv) with title (item 2 of argv)", "-e", "end run", body, title])
        .output();
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn notify_blocking(_title: &str, _body: &str) {}

// ------------------------------------------------------------------ sounds

fn wav(s: Sound) -> &'static [u8] {
    match s {
        Sound::Pm => include_bytes!("../assets/pm.wav"),
        Sound::Mention => include_bytes!("../assets/mention.wav"),
        Sound::FriendRequest => include_bytes!("../assets/friend_request.wav"),
        Sound::FriendOnline => include_bytes!("../assets/friend_online.wav"),
        Sound::FriendOffline => include_bytes!("../assets/friend_offline.wav"),
        Sound::FriendPlaying => include_bytes!("../assets/friend_playing.wav"),
        Sound::FriendStatus => include_bytes!("../assets/friend_status.wav"),
    }
}

#[cfg(windows)]
pub fn play(s: Sound) {
    use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
    // SAFETY: SND_MEMORY reads the WAV from a 'static buffer that outlives the async playback.
    unsafe {
        PlaySoundW(wav(s).as_ptr() as *const u16, std::ptr::null_mut(), SND_MEMORY | SND_ASYNC | SND_NODEFAULT);
    }
}

#[cfg(not(windows))]
pub fn play(s: Sound) {
    let data = wav(s);
    std::thread::spawn(move || {
        let path = std::env::temp_dir().join(format!("barchat-{}", s.file()));
        if std::fs::read(&path).ok().as_deref() != Some(data) {
            let tmp = path.with_extension("wav.tmp");
            if std::fs::write(&tmp, data).is_err() || std::fs::rename(&tmp, &path).is_err() {
                return;
            }
        }
        let players: &[&str] = if cfg!(target_os = "macos") { &["afplay"] } else { &["paplay", "aplay"] };
        for p in players {
            if std::process::Command::new(p).arg(&path).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().is_ok_and(|s| s.success()) {
                return;
            }
        }
    });
}

// ------------------------------------------------------------------ the tray

pub use tray_impl::Tray;

#[cfg(any(windows, target_os = "macos"))]
mod tray_impl {
    use super::{icon_rgba, Presence, TrayAction};
    use std::sync::mpsc::{channel, Receiver};
    use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{Icon, MouseButton, TrayIcon, TrayIconBuilder, TrayIconEvent};

    pub struct Tray {
        icon: TrayIcon,
        online: CheckMenuItem,
        away: CheckMenuItem,
        mute: CheckMenuItem,
        logout: MenuItem,
        ids: Vec<(tray_icon::menu::MenuId, TrayAction)>,
        rx: Receiver<TrayAction>,
        shown: Option<(Presence, bool, String)>,
    }

    fn icon(p: Presence) -> Option<Icon> {
        Icon::from_rgba(icon_rgba(32, Some(p)), 32, 32).ok()
    }

    impl Tray {
        /// Must be called on the main thread, after the event loop exists.
        pub fn new(wake: impl Fn() + Send + Sync + Clone + 'static) -> Option<Tray> {
            let show = MenuItem::new("Show barchat", true, None);
            let online = CheckMenuItem::new("Online", false, false, None);
            let away = CheckMenuItem::new("Away", false, false, None);
            let mute = CheckMenuItem::new("Mute sounds", true, false, None);
            let logout = MenuItem::new("Log out", false, None);
            let quit = MenuItem::new("Quit", true, None);
            let menu = Menu::new();
            menu.append_items(&[&show, &PredefinedMenuItem::separator(), &online, &away, &PredefinedMenuItem::separator(), &mute, &logout, &quit]).ok()?;
            let ids = vec![
                (show.id().clone(), TrayAction::Show),
                (online.id().clone(), TrayAction::Online),
                (away.id().clone(), TrayAction::Away),
                (mute.id().clone(), TrayAction::ToggleMute),
                (logout.id().clone(), TrayAction::Logout),
                (quit.id().clone(), TrayAction::Quit),
            ];
            let (tx, rx) = channel();
            {
                let tx = tx.clone();
                let ids = ids.clone();
                let wake = wake.clone();
                MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |e: MenuEvent| {
                    if let Some((_, a)) = ids.iter().find(|(id, _)| *id == e.id) {
                        let _ = tx.send(*a);
                        wake();
                    }
                })));
            }
            TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| {
                // Windows: double-click opens the window, as tray apps do there; macOS: one click
                let show = if cfg!(target_os = "macos") {
                    matches!(e, TrayIconEvent::Click { button: MouseButton::Left, .. })
                } else {
                    matches!(e, TrayIconEvent::DoubleClick { button: MouseButton::Left, .. })
                };
                if show {
                    let _ = tx.send(TrayAction::Show);
                    wake();
                }
            }));
            let icon = TrayIconBuilder::new()
                .with_menu(Box::new(menu))
                .with_tooltip("barchat - offline")
                .with_icon(icon(Presence::Offline)?)
                .with_menu_on_left_click(false)
                .build()
                .ok()?;
            Some(Tray { icon, online, away, mute, logout, ids, rx, shown: None })
        }

        pub fn set(&mut self, p: Presence, muted: bool, tooltip: &str) {
            let want = (p, muted, tooltip.to_string());
            if self.shown.as_ref() == Some(&want) {
                return;
            }
            if self.shown.as_ref().map(|s| s.0) != Some(p) {
                let _ = self.icon.set_icon(icon(p));
            }
            let _ = self.icon.set_tooltip(Some(tooltip));
            let logged_in = p != Presence::Offline;
            self.online.set_enabled(logged_in);
            self.away.set_enabled(logged_in);
            self.online.set_checked(p == Presence::Online);
            self.away.set_checked(p == Presence::Away);
            self.logout.set_enabled(logged_in);
            self.mute.set_checked(muted);
            self.shown = Some(want);
            let _ = &self.ids;
        }

        pub fn poll(&mut self) -> Vec<TrayAction> {
            self.rx.try_iter().collect()
        }
    }
}

#[cfg(target_os = "linux")]
mod tray_impl {
    use super::{icon_rgba, Presence, TrayAction};
    use ksni::blocking::{Handle, TrayMethods};
    use ksni::menu::{CheckmarkItem, StandardItem};
    use ksni::MenuItem;
    use std::sync::mpsc::{channel, Receiver, Sender};
    use std::sync::Arc;

    struct Sni {
        presence: Presence,
        muted: bool,
        tooltip: String,
        tx: Sender<TrayAction>,
        wake: Arc<dyn Fn() + Send + Sync>,
    }

    impl Sni {
        fn act(&self, a: TrayAction) {
            let _ = self.tx.send(a);
            (self.wake)();
        }
    }

    impl ksni::Tray for Sni {
        fn id(&self) -> String {
            "barchat".into()
        }
        fn title(&self) -> String {
            "barchat".into()
        }
        fn activate(&mut self, _x: i32, _y: i32) {
            self.act(TrayAction::Show);
        }
        fn icon_pixmap(&self) -> Vec<ksni::Icon> {
            let mut data = icon_rgba(32, Some(self.presence));
            for px in data.as_chunks_mut::<4>().0 {
                px.rotate_right(1); // RGBA -> ARGB
            }
            vec![ksni::Icon { width: 32, height: 32, data }]
        }
        fn tool_tip(&self) -> ksni::ToolTip {
            ksni::ToolTip { title: self.tooltip.clone(), ..Default::default() }
        }
        fn menu(&self) -> Vec<MenuItem<Self>> {
            let on = self.presence != Presence::Offline;
            vec![
                StandardItem { label: "Show barchat".into(), activate: Box::new(|t: &mut Sni| t.act(TrayAction::Show)), ..Default::default() }.into(),
                MenuItem::Separator,
                CheckmarkItem { label: "Online".into(), enabled: on, checked: self.presence == Presence::Online, activate: Box::new(|t: &mut Sni| t.act(TrayAction::Online)), ..Default::default() }.into(),
                CheckmarkItem { label: "Away".into(), enabled: on, checked: self.presence == Presence::Away, activate: Box::new(|t: &mut Sni| t.act(TrayAction::Away)), ..Default::default() }.into(),
                MenuItem::Separator,
                CheckmarkItem { label: "Mute sounds".into(), checked: self.muted, activate: Box::new(|t: &mut Sni| t.act(TrayAction::ToggleMute)), ..Default::default() }.into(),
                StandardItem { label: "Log out".into(), enabled: on, activate: Box::new(|t: &mut Sni| t.act(TrayAction::Logout)), ..Default::default() }.into(),
                StandardItem { label: "Quit".into(), activate: Box::new(|t: &mut Sni| t.act(TrayAction::Quit)), ..Default::default() }.into(),
            ]
        }
    }

    pub struct Tray {
        handle: Handle<Sni>,
        rx: Receiver<TrayAction>,
        shown: Option<(Presence, bool, String)>,
    }

    impl Tray {
        pub fn new(wake: impl Fn() + Send + Sync + Clone + 'static) -> Option<Tray> {
            let (tx, rx) = channel();
            let sni = Sni { presence: Presence::Offline, muted: false, tooltip: "barchat - offline".into(), tx, wake: Arc::new(wake) };
            let handle = sni.spawn().ok()?;
            Some(Tray { handle, rx, shown: None })
        }

        pub fn set(&mut self, p: Presence, muted: bool, tooltip: &str) {
            let want = (p, muted, tooltip.to_string());
            if self.shown.as_ref() == Some(&want) {
                return;
            }
            let t = tooltip.to_string();
            self.handle.update(move |s| {
                s.presence = p;
                s.muted = muted;
                s.tooltip = t;
            });
            self.shown = Some(want);
        }

        pub fn poll(&mut self) -> Vec<TrayAction> {
            self.rx.try_iter().collect()
        }
    }
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
mod tray_impl {
    use super::{Presence, TrayAction};
    pub struct Tray;
    impl Tray {
        pub fn new(_wake: impl Fn() + Send + Sync + Clone + 'static) -> Option<Tray> {
            None
        }
        pub fn set(&mut self, _p: Presence, _muted: bool, _tooltip: &str) {}
        pub fn poll(&mut self) -> Vec<TrayAction> {
            Vec::new()
        }
    }
}
