# barchat 0.1

A small ICQ-style chat client for the Beyond All Reason lobby: a contacts tree (friends with
presence, friend requests, channels, private chats, unread counts) and conversation tabs.
Python 3.12, standard library only (tkinter, socket, ssl, ctypes).

## Run

```
cd C:\Users\cyphernormie\barchat
python -m barchat
```

Type your own BAR username and password. Defaults: `server4.beyondallreason.info`, port `8200`,
encryption `none` (see below why).

- Double-click a friend or private chat to open it, a channel to switch to it.
- Right-click a friend request to accept or decline; right-click a friend to message or unfriend.
- "Join channel" lists the server's channels (or type a name). "Close tab" leaves the channel.
- In a channel, `/me text` sends an action (SAYEX). The *server* tab sends raw protocol lines.
- Logging in here signs out any other session of the same account (Teiserver disconnects the older
  one: `login.ex`, "Already logged in"), e.g. your running BAR lobby.

Try it offline against the fake server:

```
python tests/fake_server.py --port 8200          # users alice/alice, bob/bob, carol/carol
python -m barchat                                # server 127.0.0.1, port 8200
```

## Tests

```
python -m unittest discover -s tests -v
```

18 tests, about 14 s, nothing touches the real server: protocol unit tests (password hash,
LOGIN line against Teiserver's own regex, CLIENTSTATUS bits, line parsing, no newline injection,
message splitting), full sessions against `tests/fake_server.py` (login and the client string,
wrong password not retried, channels with join/leave/members/unread/`/me`/join refused, private
messages with the server's echo, friends' presence online/in game/away/offline, friend request
then accept/unfriend, PING keepalive, reconnect after a drop that rejoins channels and keeps
history, rate limiting), STLS upgrade with a throwaway self-signed certificate (skipped without
`openssl`), DPAPI "remember me" round trip, and a GUI smoke test driving the real window.

## Protocol and server (researched 2026-12-08)

| What | Value | Source |
|---|---|---|
| Server | `server4.beyondallreason.info:8200`, protocol `spring` | the BAR launcher's own config (`data/config.json` and `data/chobby_config.json` of a BAR install: `"address": "server4.beyondallreason.info", "port": 8200, "protocol": "spring"`) |
| Protocol | SpringRTS lobby protocol, text lines over TCP | [teiserver `spring_in.ex`](https://github.com/beyond-all-reason/teiserver/blob/main/lib/teiserver/protocols/spring/spring_in.ex), [`spring_out.ex`](https://github.com/beyond-all-reason/teiserver/blob/main/lib/teiserver/protocols/spring/spring_out.ex), [protocol description](https://springrts.com/dl/LobbyProtocol/ProtocolDescription.html) |
| TLS | Teiserver supports `STLS` on 8200 and direct TLS on 8201 **when configured** ([`config.exs`](https://github.com/beyond-all-reason/teiserver/blob/main/config/config.exs) listeners, `SpringTcpServer.can_use_tls?`). On server4 today it is not: a probe (greeting and `STLS` only, no login) got `s.system.disconnect Terminate` for `STLS`, and port 8201 refuses connections. The official client (Chobby) also connects in plain TCP ([`interface_shared.lua`](https://github.com/beyond-all-reason/BYAR-Chobby/blob/master/libs/liblobby/lobby/interface_shared.lua) `Connect`). | see left |
| Tachyon | The new protocol, used only by the pre-release [bar-lobby](https://github.com/beyond-all-reason/bar-lobby) ("the production server (server4) isn't setup for the new client"). Not used here. | bar-lobby README |
| Login | `LOGIN user base64(md5(password)) 0 * barchat 0.1\t<install id>`. Teiserver refuses a login whose second tab field is empty or `0 0` ("LobbyHash/UserID missing in login", [`login.ex`](https://github.com/beyond-all-reason/teiserver/blob/main/lib/teiserver/account/login.ex)). Chobby puts hashes of the MAC address and system info there ([`lobby.lua`](https://github.com/beyond-all-reason/BYAR-Chobby/blob/master/libs/liblobby/lobby/lobby.lua) `self.agent`); barchat puts a random per-install id (`barchat-<uuid>`), which says nothing about your hardware. | see left |
| Rate limit | 200 commands a minute per connection, else "Flood protection" disconnect (`teiserver_configs.ex`, `spring_tcp_server.ex flood_protect?`). barchat sends at most 120 a minute (burst 20). Messages are cut to 256 characters (the server keeps 257). | see left |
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

- **The connection is not encrypted on server4**, the same as the official client: the password
  hash (unsalted base64 MD5) crosses the network in clear and is replayable by anyone who can read
  your traffic. If the server enables TLS, choose `stls` (or `tls` on its TLS port) on the login
  screen; barchat verifies the certificate and refuses to log in if `STLS` is refused.
- The plain password is never stored, logged or sent: it is hashed at once and the field cleared.
- "Remember me" (Windows): `%APPDATA%\barchat\remember.bin` holds the username and the protocol
  hash (what LOGIN needs), encrypted with Windows DPAPI for your Windows account. Elsewhere it keeps
  only the username. "Forget saved login" deletes it. `%APPDATA%\barchat\config.json` keeps the
  server settings, the install id and (with "remember me") the username, never a secret.
- Nothing is written to log files. `BARCHAT_HOME` moves the settings folder (the tests use a temp one).

## Not implemented

Battle rooms (hosting, joining, battle status, starting games), registration and password or email
changes, accepting the user agreement (log in once with the official client for that), ignore and
block lists, chat history from the server (Teiserver keeps none for the Spring protocol), the
Tachyon protocol, Steam login, notifications or sounds, and showing users' countries or ranks
beyond what CLIENTSTATUS gives. The login queue (`QUEUED`) is shown and waited out, untested
against the real server.

## Files

- `barchat/protocol.py` - line parsing and command building (pure)
- `barchat/state.py` - users, presence, channels, PMs, friends, unread counts
- `barchat/client.py` - connection thread: connect, STLS, login, rate-limited send, PING, reconnect
- `barchat/store.py` - settings, install id, DPAPI "remember me"
- `barchat/gui.py` - the tkinter window
- `tests/fake_server.py`, `tests/test_barchat.py`

Why tkinter and not a local web page: it ships with Python, needs no HTTP server, no browser,
no JavaScript and no open local port, and one process holds the socket and the window.
