# barchat

**Chat on the Beyond All Reason lobby without starting the game.** A small ICQ-style window: your
friends with their presence, friend requests, channels, private chats and unread counts, in one
standalone program for Windows, macOS and Linux.

![barchat](docs/thumb.png)

![barchat in use: logging in, joining #main, talking, a private message, a friend request, away](docs/demo.gif)

*Recorded against the local fake server (`tests/fake_server.py`) with its demo users alice, bob and
carol. No real account or server was used.*

## What it does

- **Contacts tree**: friends with presence (playing, in a battle room, online, away, logged in with no status sent, offline), friend requests with
  Accept and Decline, your channels, your private chats. Unread counts show on each.
- **Conversation tabs** for channels and private chats, with the channel's member list beside them.
  You can use `/me` actions, `/join name`, `/leave` and `/help`, and send raw protocol lines from the *server* tab. A line starting with `$` (`$help`, the server's own commands) goes to the Coordinator as a private message, and its answer opens in the Coordinator tab; `!` commands belong to battle-room autohosts, which barchat doesn't join.
- **Tray icon** that shows your presence (green online, yellow away, grey offline), with a menu:
  Show, Online, Away, Mute sounds, Log out, Quit.
- **Notifications and sounds** for private messages, lines that mention your name, friend requests and
  friends' status changes, each with its own sound. They stay quiet while you are already looking at that conversation. Both can be switched off (Options).
- **Stays connected**: it sends a PING after 30 s of silence and treats 75 s without a reply as a
  drop. It then reconnects with a backoff from 15 s doubling up to 5 min, rejoins your channels and
  keeps the history. It never retries a refused login.
- **Chat history** on your computer: channels and private chats come back when you reopen them.
- **Polite to the server**: at most 120 commands a minute (bursts of 20), messages cut at 256
  characters, line breaks stripped (no command injection).

## Install

**Release binary (recommended).** Download the archive for your system from the
[releases](../../releases): `barchat-<version>-windows-x64.zip`, `-linux-x64.tar.gz` or
`-macos-arm64.tar.gz`. Unpack it and run `barchat` (`barchat.exe` on Windows). It is one file and
needs no installer. Settings go to `%APPDATA%\barchat` (Windows), `~/Library/Application
Support/barchat` (macOS) or `~/.config/barchat` (Linux).

**From source.** Install [Rust](https://rustup.rs), then:

```
cd rust
cargo build --release
./target/release/barchat        # target\release\barchat.exe on Windows
```

On Linux the window and tray need `libxkbcommon`, `libgl1`, the xcb libraries and D-Bus (on
Debian/Ubuntu: `libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev libxkbcommon-dev
libgl1-mesa-dev libdbus-1-dev`). The tray uses the StatusNotifierItem protocol (KDE, and GNOME with
the AppIndicator extension).

## Using it

Type your own BAR username and password. The defaults are `server4.beyondallreason.info`, port
`8200`, encryption `none` (see *Protocol and server* for why).

- Double-click a friend, a channel or a private chat to open it. Double-click a member in the
  member list to message them.
- Right-click a friend to message or unfriend them. Accept or decline requests in place.
- **Chat > Join channel...** lists the server's channels, or you can type a name.
- Closing a channel's tab leaves the channel.
- The server allows one login per account, so logging in here would log BAR's lobby out. While BAR
  is running, barchat waits and logs in when it closes; "Log in now" in the status bar logs in
  anyway (Options > Wait while BAR is running).

## Settings

| Setting | Where | Default |
|---|---|---|
| Server, port, encryption (`none`, `stls`, `tls`) | login screen | `server4.beyondallreason.info`, `8200`, `none` |
| Remember me | login screen | off |
| Log in automatically at startup (with a remembered login) | Options | on |
| Wait while BAR is running (log in when it closes, instead of logging BAR's lobby out) | Options | on |
| Receive every player's status (log in as `barchat-<version>`, or `skylobby-barchat` on a server that doesn't list barchat yet; see *Login* below) | Options | on |
| Flood protection: commands a minute, burst | Options > Flood protection... | 120, 20 (the server allows 200 a minute) |
| Minimize to tray when the window is closed | Options | on |
| Notifications for private messages and mentions | Options | on |
| Mute sounds | Options, or the tray menu | off |
| Show only online players (offline friends and private chats leave the lists, except a chat in view or with unread messages) | Options | off |
| Show friends' status changes in chat | Options | on |
| Notify me of every friend's status change | Options | off (only the friends you pick: right-click a friend > Notify me when their status changes) |

They are kept in `config.json` in the settings folder, which never holds a secret.

Chat history is kept in the same folder, under `history/<account>/`: one file per channel (`chan_<name>.jsonl`) and per private chat (`pm_<user>.jsonl`), one message per line, appended as messages arrive. Reopening a conversation shows its last 2000 messages. Only messages and /me actions are kept, not system lines. Delete the folder to forget it.

### Environment

| Variable | What it does |
|---|---|
| `BARCHAT_HOME` | use this folder for settings instead of the default |
| `BARCHAT_SELFTEST=host:port` | run the built-in self-test against a fake server on this machine (loopback only), print the result and exit 0/1. It needs no window. |

## Tips

- Lines that mention your name are drawn in bold blue and raise a notification.
- Try it offline first: `python tests/fake_server.py --port 8200` (users alice/alice, bob/bob,
  carol/carol), then log in to `127.0.0.1` port `8200`.
- **Options > Play the sounds** plays every notification sound once, in turn: private message, mention, friend request, friend logged in, went offline, started playing, other status change.

## Windows says the app is not safe

The release binaries are not code-signed yet, so Windows SmartScreen warns about an unknown
publisher the first time. Choose **More info > Run anyway**. To check the download, compare its
SHA-256 with the `.sha256` file next to it in the release (`certutil -hashfile barchat-...zip
SHA256`). You can also build it yourself from source (above). The release workflow signs the
Windows build as soon as a certificate (`WINDOWS_PFX_BASE64`, `WINDOWS_PFX_PASSWORD`) or SignPath is
configured.

On macOS, an unsigned app is blocked by Gatekeeper the first time. Right-click it and choose
**Open**, or run `xattr -d com.apple.quarantine barchat`.

## Building and releasing

`.github/workflows/build.yml` runs on every tag (and on demand) for Windows x64, Linux x64 and
macOS arm64. For each system it runs:

1. clippy with warnings as errors
2. the tests
3. the release build
4. the **built binary's self-test** against the fake server
5. packing `barchat-<version>-<os>-<arch>` with the README, the licence and the icon, plus a `.sha256`
6. attaching the archives to the GitHub release

## Tests

```
cd rust
cargo test
```

There are 37 tests (20 unit tests, 17 sessions), taking about 3 s, and none of them touches the
real server.

- **Protocol unit tests**: password hash, LOGIN line, CLIENTSTATUS bits, line parsing, no newline
  injection, message splitting, friend commands.
- **State tests**: presence, unread counts, whole-word mentions, friends' status changes, a new
  friend request alerting while the login's list doesn't, offline contacts hidden unless unread or
  in view, bounded history that survives a restart.
- **Store tests**: `config.json` holds no secret, the install id is stable, and on Windows the
  DPAPI "remember me" round trip works.
- **Desktop tests**: only BAR's own engine counts as BAR running, links found in text, a sound for
  every kind of notification. Plus the send rate staying below the server's limit.
- **Full sessions against the Python fake server** (`tests/fake_server.py`, driven by
  `rust/tests/fake_ctl.py`):
  - login, where only the hash is sent and the client is named
  - a wrong password, which is never retried
  - channels: join, leave, members, unread, `/me`, a refused join
  - private messages both ways, with the server's echo
  - friends' presence, a friend request then accept and unfriend, and away
  - the PING keepalive
  - a reconnect that rejoins channels and keeps the history
  - the rate cap
  - an STLS upgrade with a throwaway CA, where a certificate from another CA is refused (needs `openssl`)
  - STLS refused by a plain server
  - a login elsewhere, after which barchat stays out
  - waiting while BAR runs, unless told to log in now
  - other players' statuses reaching only a lobby the server lists by name
  - logging in as `barchat-<version>`, and the `skylobby-barchat` fallback on a server that doesn't
    list barchat yet
- **The interface itself, driven headless**: it logs in, joins, sees a message, gets a PM, answers,
  sends `/me` and logs out. It refuses any target but this machine.

`python -m unittest discover -s tests -v` runs the Python reference version's 18 tests.

The demo above is recorded with
`cargo run --release --example record_demo -- <fake server port> <frames dir>`, then
`python tools/make_gif.py <frames dir> 120`.

## Protocol and server (researched 2026-12-08, statuses 2026-12-09)

| What | Value | Source |
|---|---|---|
| Server | `server4.beyondallreason.info:8200`, protocol `spring` | the BAR launcher's own config (`data/config.json` and `data/chobby_config.json` of a BAR install: `"address": "server4.beyondallreason.info", "port": 8200, "protocol": "spring"`) |
| Protocol | SpringRTS lobby protocol, text lines over TCP | [teiserver `spring_in.ex`](https://github.com/beyond-all-reason/teiserver/blob/main/lib/teiserver/protocols/spring/spring_in.ex), [`spring_out.ex`](https://github.com/beyond-all-reason/teiserver/blob/main/lib/teiserver/protocols/spring/spring_out.ex), [protocol description](https://springrts.com/dl/LobbyProtocol/ProtocolDescription.html) |
| TLS | Teiserver supports `STLS` on 8200 and direct TLS on 8201 **when configured** ([`config.exs`](https://github.com/beyond-all-reason/teiserver/blob/main/config/config.exs) listeners, `SpringTcpServer.can_use_tls?`). On server4 today it is not: a probe (greeting and `STLS` only, no login) got `s.system.disconnect Terminate` for `STLS`, and port 8201 refuses connections. The official client (Chobby) also connects in plain TCP ([`interface_shared.lua`](https://github.com/beyond-all-reason/BYAR-Chobby/blob/master/libs/liblobby/lobby/interface_shared.lua) `Connect`). | see left |
| Tachyon | The new protocol, used only by the pre-release [bar-lobby](https://github.com/beyond-all-reason/bar-lobby) ("the production server (server4) isn't setup for the new client"). Not used here. | bar-lobby README |
| Login | `LOGIN user base64(md5(password)) 0 * barchat-<version>\t<install id>` (`barchat <version>` with Options > Receive every player's status off). Teiserver sends other players' statuses (playing, away) and battle-room joins only to the lobbies it lists by name, `LuaLobby Chobby`, `skylobby`, `modlobby` and, since [teiserver#1865](https://github.com/beyond-all-reason/teiserver/pull/1865), `barchat` ([`spring_in.ex`](https://github.com/beyond-all-reason/teiserver/blob/main/lib/teiserver/protocols/spring/spring_in.ex) `@optimisation_level`), reading the name's leading letters and spaces (`login.ex`): `barchat-0.5.6` reads as `barchat`, `barchat 0.5.6` as `barchat ` (not listed). Any other lobby hears only bots', moderators' and its own battle's statuses, so its players show as "logged in". A listed lobby gets every online player's status before `LOGININFOEND`, an unlisted one only bots' and moderators' (`do_login_accepted`): when a player is left without one, the server doesn't list `barchat` yet, and barchat logs in again at once as `skylobby-barchat <version>`, which counts as skylobby, and keeps that name until it logs out. Teiserver refuses a login whose second tab field is empty or `0 0` ("LobbyHash/UserID missing in login", [`login.ex`](https://github.com/beyond-all-reason/teiserver/blob/main/lib/teiserver/account/login.ex)). Chobby puts hashes of the MAC address and system info there ([`lobby.lua`](https://github.com/beyond-all-reason/BYAR-Chobby/blob/master/libs/liblobby/lobby/lobby.lua) `self.agent`); barchat puts a random per-install id (`barchat-<uuid>`), which says nothing about your hardware. | see left |
| Rate limit | 200 commands a minute per connection, else "Flood protection" disconnect (`teiserver_configs.ex`, `spring_tcp_server.ex flood_protect?`). barchat queues everything it sends and sends at most 120 a minute (burst 20), adjustable in Options > Flood protection, never up to the limit. Messages are cut to 256 characters (the server keeps 257). | see left |
| Keepalive | the server drops a connection silent for 120 s (`config.exs heartbeat_timeout`); Chobby PINGs every 30 s. barchat PINGs after 30 s without sending, and treats 75 s without any reply as a drop. | see left |
| Login attempts | 3 per refresh window (`system.Login limit count`). barchat reconnects after a drop with backoff 15 s doubling to 5 min, and never retries a refused login. | see left |

Used commands: `LOGIN`, `PING`, `EXIT`, `STLS`, `CHANNELS`, `JOIN`, `LEAVE`, `SAY`, `SAYEX`,
`SAYPRIVATE`, `FRIENDLIST`, `FRIENDREQUESTLIST`, `FRIENDREQUEST`, `ACCEPTFRIENDREQUEST`,
`DECLINEFRIENDREQUEST`, `UNFRIEND` (all `userName=<name>`). Read: `TASSERVER`, `ACCEPTED`,
`DENIED`, `QUEUED`, `AGREEMENT*`, `MOTD`, `SERVERMSG`, `ADDUSER`, `REMOVEUSER`, `CLIENTSTATUS`
(bit 0 in game, 1 away, 2-4 rank, 5 moderator, 6 bot: teiserver `spring.ex`), `JOINEDBATTLE`,
`LEFTBATTLE`, `LOGININFOEND`, `CHANNEL(S)`, `ENDOFCHANNELS`, `JOIN`, `JOINFAILED`, `JOINED`, `LEFT`,
`CLIENTS`, `CHANNELTOPIC`, `SAID`, `SAIDEX`, `SAIDPRIVATE`, the `SAYPRIVATE` echo, the friend lists
(the server re-sends the whole list whenever it changes), `NO`, `s.system.disconnect`.

## Security and privacy

- **The connection is not encrypted on server4**, and neither is the official client's. The
  password hash (unsalted base64 MD5) crosses the network in the clear, and anyone who can read
  your traffic can replay it. If the server enables TLS, choose `stls` (or `tls` on its TLS port)
  on the login screen. barchat then verifies the certificate, and refuses to log in if `STLS` is
  refused.
- The plain password is never stored, logged or sent. It is hashed the moment you press Log in, and
  the field is wiped.
- On Windows, "Remember me" keeps the username and the protocol hash (what LOGIN needs) in
  `remember.bin`, encrypted with DPAPI for your Windows account. On macOS and Linux it keeps only
  the username. "Forget saved login" deletes it.
- barchat and BAR's lobby log in to the same account, and the server allows one login per account: each login logs the other one out. So barchat doesn't log in while BAR runs (it looks for BAR's engine, `spring.exe` / `spring`, in the process list every 5 s while it waits) and logs in when BAR closes; the status bar's "Log in now" logs in anyway. If the account logs in somewhere else while barchat is on (the server says `s.system.disconnect Logged out`), barchat doesn't log back in: with BAR running it waits for BAR to close, otherwise it goes back to the login form.
- Only one barchat runs at a time: the first listens on `127.0.0.1:47813` (this computer only), and a second start asks it to show its window and ends. Two copies would log the same account in twice, and the server drops each login in turn.
- Chat history stays in your settings folder (see *Settings*); nothing else is written to log files. Notifications show the sender and the line, and nothing leaves
  your machine except the lobby connection.

## Not implemented

- Battle rooms: hosting, joining, battle status, starting games.
- Registration, and password or email changes.
- Accepting the user agreement. Log in once with the official client for that.
- Ignore and block lists.
- Chat history from the server. Teiserver keeps none for the Spring protocol.
- The Tachyon protocol and Steam login.
- Countries or ranks beyond what CLIENTSTATUS gives.

The login queue (`QUEUED`) is shown and waited out, but it is untested against the real server.
On macOS and Linux the tray, notifications and sounds compile and are built by the workflow, but
they have not been tried by hand.

## Files

- `rust/src/protocol.rs`: line parsing and command building (pure)
- `rust/src/state.rs`: users, presence, channels, PMs, friends, unread counts, mentions
- `rust/src/client.rs`: the connection thread (connect, STLS/TLS, login, rate-limited send,
  PING, reconnect) and the session
- `rust/src/store.rs`: settings, install id, DPAPI "remember me"
- `rust/src/gui.rs`: the window (egui)
- `rust/src/desktop.rs`: tray, notifications, sounds, the icon with its presence dot
- `rust/src/history.rs`: chat history on disk
- `rust/src/single.rs`: one barchat at a time (the loopback port)
- `rust/src/selftest.rs`: the built-in self-test
- `rust/assets/*.wav`: one sound per kind of notification, made by `tools/make_sounds.py`
- `icon.png`, `icon.ico`: made by `tools/make_icon.py`

### The Python reference version

`barchat/` is the first version: Python 3.12, standard library only (tkinter). It is kept as it
was, and runs with `python -m barchat`. It has no tray, notifications or sounds.

## Changes

**0.5.6**

- barchat logs in under its own name, `barchat-0.5.6`: teiserver now lists barchat among the lobbies it sends every player's status to ([teiserver#1865](https://github.com/beyond-all-reason/teiserver/pull/1865)). On a server that doesn't yet, barchat sees it at login and logs in again at once as `skylobby-barchat`, as 0.5.3 to 0.5.5 did.

**0.5.5**

- Options > Show only online players: offline friends and private chats leave the contact lists. A private chat open in view or with unread messages stays. The Friends header still counts all friends.
- Notifications came as "Windows PowerShell" with its icon: they were sent under PowerShell's app id. barchat now registers its own (`HKCU\Software\Classes\AppUserModelId\hclivess.barchat`, with its name and the icon written to the settings folder) and sends them under it.

**0.5.4**

- Every kind of notification has its own sound: private message, mention, friend request, a friend logging in, going offline, starting to play, and any other status change. Friend status notifications used to be silent; Mute sounds silences them all.
- A new friend request now gives a notification (it was only a line in the server tab).
- Options > Play the sounds plays all of them in turn (it played only the private message sound).

**0.5.3**

- Players' statuses. Teiserver sends who is playing or away only to the lobbies it lists by name, so 0.5.2 and earlier showed everyone as online. barchat now logs in as `skylobby-barchat` (Options > Receive every player's status, on). Off, players whose status isn't sent show as "logged in" instead of a guessed "online".

**0.5.2**

- `/help` lists barchat's commands. A line starting with `$` (`$help`, the server's commands) goes to the Coordinator as a private message, whose answer opens in its tab, instead of into the channel. A `!` command in a channel gets a note: those are for battle-room autohosts.

**0.5.1**

- Doesn't log BAR out: while BAR is running barchat waits and logs in when BAR closes (Options > Wait while BAR is running, on; "Log in now" in the status bar). Logged out because the account logged in elsewhere, it no longer logs back in.
- Double-clicking the tray icon brings the window back again (the window's work now runs while it is minimised, so messages and notifications are handled in the tray too).

**0.5.0**

- Log in automatically at startup when the login is remembered (Options, on by default).
- Links open in the browser (Help > Project page, About); right-click a chat line with a link > Open.
- One barchat at a time: starting it again brings the running one to the front.
- Options > Flood protection: the send queue's pace (commands a minute, burst), changed live; the status bar shows what waits in the queue, and a flood disconnect is explained in the server tab.

**0.4.1**

- Options for friends' status changes: show them in chat (on by default), and notify for every friend (off: only the friends you pick).

**0.4.0**

- Chat history: channels and private chats are saved and come back when you reopen them.
- Quoting: right-click a line > Quote puts it in the input, your reply after it. Copy copies the line.

**0.3.0**

- A friend's status changes (logged in, joined or left a battle room, started or finished playing, went offline) show in the server tab and their private chat. Right-click a friend > "Notify me when their status changes" turns on tray notifications for that friend.
- Options > Minimize to tray (on by default). Friends in a running game show as "playing".

**0.2.0**

- Rewritten in Rust as one standalone program for Windows, macOS and Linux.
- Tray icon with presence and a menu. The window's X minimises it to the tray (Options > Minimize to tray, on by default); Quit in the tray or File menu ends it.
- Notifications and sounds for private messages and mentions, with a mute option.
- Mentions highlighted. A joined channel comes to the front.
- Built-in self-test, and a release workflow with per-OS archives and checksums.

**0.1**

- The Python/tkinter version.
