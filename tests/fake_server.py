"""A tiny fake Teiserver: just enough of the SpringRTS lobby protocol, in Teiserver's own reply
formats (spring_out.ex), to exercise barchat offline: login, channels, PMs, friends, presence,
PING, STLS. Never talks to the real server.

Run it by hand to try the GUI:   python tests/fake_server.py --port 8200
Then log in to localhost:8200 as alice / alice (or bob / bob, carol / carol).
"""
from __future__ import annotations

import argparse
import base64
import hashlib
import re
import socket
import ssl
import threading
import time


def _h(pw: str) -> str:
    return base64.b64encode(hashlib.md5(pw.encode()).digest()).decode()


class Conn:
    def __init__(self, server: "FakeServer", sock: socket.socket, addr):
        self.server, self.sock, self.addr = server, sock, addr
        self.name: str | None = None
        self.status = 0
        self.channels: set[str] = set()
        self.received: list[str] = []
        self.lobby = ""
        self.lobby_hash = ""
        self.lock = threading.Lock()
        self.alive = True

    def send(self, text: str):
        if not text.endswith("\n"):
            text += "\n"
        with self.lock:
            try:
                self.sock.sendall(text.encode())
            except OSError:
                self.alive = False

    def close(self):
        self.alive = False
        try:
            self.sock.shutdown(socket.SHUT_RDWR)
        except OSError:
            pass
        try:
            self.sock.close()
        except OSError:
            pass


class FakeServer:
    def __init__(self, host="127.0.0.1", port=0, certfile=None, keyfile=None, rate_per_min=200):
        self.users = {"alice": _h("alice"), "bob": _h("bob"), "carol": _h("carol")}
        self.ids = {n: str(i + 100) for i, n in enumerate(self.users)}
        self.friends: dict[str, set[str]] = {"alice": {"bob"}, "bob": {"alice"}, "carol": set()}
        self.requests: dict[str, set[str]] = {n: set() for n in self.users}  # incoming
        self.channels: dict[str, set[str]] = {"main": set(), "newbies": set()}
        self.conns: list[Conn] = []
        self.online: dict[str, Conn] = {}
        self.log: list[tuple[str, str]] = []   # (user or addr, line) of every line received
        self.logins: list[tuple[str, str, str]] = []  # (user, lobby, lobby_hash)
        self.rate_per_min = rate_per_min
        self.status_lobbies = self.STATUS_LOBBIES
        self.lock = threading.RLock()
        self.ctx = None
        if certfile:
            self.ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            self.ctx.load_cert_chain(certfile, keyfile)
        self.sock = socket.create_server((host, port))
        self.port = self.sock.getsockname()[1]
        self._stop = False
        threading.Thread(target=self._accept, daemon=True).start()

    # ------------------------------------------------------------ plumbing
    def _accept(self):
        while not self._stop:
            try:
                s, addr = self.sock.accept()
            except OSError:
                return
            c = Conn(self, s, addr)
            with self.lock:
                self.conns.append(c)
            threading.Thread(target=self._serve, args=(c,), daemon=True).start()

    def close(self):
        self._stop = True
        self.sock.close()
        for c in list(self.conns):
            c.close()

    def kick(self, name: str):
        """Simulate a network drop for that user."""
        c = self.online.get(name)
        if c:
            c.close()

    # teiserver sends other players' statuses only to the lobbies it lists by name, read as the
    # name's leading letters and spaces (spring_in.ex @optimisation_level, login.ex); "barchat"
    # since teiserver#1865. A test sets status_lobbies to play an older server.
    STATUS_LOBBIES = ("LuaLobby Chobby", "skylobby", "modlobby", "barchat")

    def gets_statuses(self, c: Conn) -> bool:
        m = re.match(r"[a-zA-Z ]+", c.lobby)
        return bool(m) and m.group(0) in self.status_lobbies

    def send_status(self, who: Conn):
        for c in list(self.online.values()):
            if c is who or self.gets_statuses(c):
                c.send(f"CLIENTSTATUS {who.name} {who.status}")

    def broadcast(self, text: str, exclude: Conn | None = None):
        for c in list(self.online.values()):
            if c is not exclude:
                c.send(text)

    def _serve(self, c: Conn):
        c.send("TASSERVER 0.38-33-ga5f3b28 * 8201 0")
        buf = b""
        stamps: list[float] = []
        try:
            while c.alive:
                data = c.sock.recv(4096)
                if not data:
                    break
                buf += data
                while b"\n" in buf:
                    raw, buf = buf.split(b"\n", 1)
                    line = raw.decode("utf-8", "replace").rstrip("\r")
                    now = time.monotonic()
                    stamps = [t for t in stamps if now - t < 60] + [now]
                    c.received.append(line)
                    with self.lock:
                        self.log.append((c.name or str(c.addr), line))
                    if len(stamps) > self.rate_per_min:
                        c.send("s.system.disconnect Flood protection")
                        return
                    if line.strip() == "STLS":
                        if self.ctx is None:
                            c.send("s.system.disconnect Terminate")
                            return
                        c.send("OK cmd=STLS")
                        c.sock = self.ctx.wrap_socket(c.sock, server_side=True)
                        c.send("TASSERVER 0.38-33-ga5f3b28 * 8201 0")
                        buf = b""
                        continue
                    self.handle(c, line)
        except OSError:
            pass
        finally:
            self._gone(c)
            c.close()

    def _gone(self, c: Conn):
        c.alive = False
        with self.lock:
            if c.name and self.online.get(c.name) is c:
                del self.online[c.name]
                for ch, members in self.channels.items():
                    if c.name in members:
                        members.discard(c.name)
                        for o in self.online.values():
                            if ch in o.channels:
                                o.send(f"LEFT {ch} {c.name}")
                self.broadcast(f"REMOVEUSER {c.name}")
            if c in self.conns:
                self.conns.remove(c)

    # ------------------------------------------------------------ protocol
    def handle(self, c: Conn, line: str):
        msg_id = ""
        m = re.match(r"^#(\d+) ", line)
        if m:
            msg_id, line = m.group(0), line[m.end():]
        cmd, _, args = line.partition(" ")
        if c.name is None and cmd not in ("LOGIN", "PING", "EXIT"):
            return
        fn = getattr(self, "do_" + cmd, None)
        if fn:
            fn(c, args, msg_id)

    def do_PING(self, c, args, mid):
        c.send(f"{mid}PONG")

    def do_EXIT(self, c, args, mid):
        c.close()

    def do_LOGIN(self, c, args, mid):
        m = re.match(r"^(\S+) (\S+) (0) ([0-9\.\*]+) ([^\t]+)?\t?([^\t]+)?\t?([^\t]+)?", args)
        if not m:
            c.send("DENIED Invalid details format")
            return
        user, pw, lobby, lobby_hash = m.group(1), m.group(2), m.group(5) or "", m.group(6) or ""
        with self.lock:
            self.logins.append((user, lobby, lobby_hash))
            if user not in self.users:
                c.send(f"DENIED No user found for '{user}'")
                return
            if lobby_hash in ("", "0 0"):
                c.send("DENIED LobbyHash/UserID missing in login")
                return
            if self.users[user] != pw:
                c.send("DENIED Invalid password")
                return
            old = self.online.get(user)
            if old:
                old.send("s.system.disconnect Logged out")  # what teiserver tells the session it drops
                old.close()
                self._gone(old)
            c.name, c.lobby, c.lobby_hash = user, lobby, lobby_hash
            self.online[user] = c
            c.send(f"ACCEPTED {user}")
            c.send('SERVERMSG @PROTOCOL_EXTENSIONS@ {"ring:originator":1}')
            c.send("MOTD Welcome to the fake Teiserver")
            for o in self.online.values():
                c.send(f"ADDUSER {o.name} XX {self.ids[o.name]} {o.lobby}")
                if o is c or self.gets_statuses(c):
                    c.send(f"CLIENTSTATUS {o.name} {o.status}")
            c.send("LOGININFOEND")
            self.broadcast(f"ADDUSER {user} XX {self.ids[user]} {lobby}", exclude=c)
            for o in list(self.online.values()):
                if o is not c and self.gets_statuses(o):
                    o.send(f"CLIENTSTATUS {user} {c.status}")

    def do_MYSTATUS(self, c, args, mid):
        c.status = int(args.strip())
        self.send_status(c)

    def do_CHANNELS(self, c, args, mid):
        out = ["CHANNELS"] + [f"CHANNEL {n} {len(m)}" for n, m in self.channels.items()] + ["ENDOFCHANNELS"]
        c.send("\n".join(out))

    def do_JOIN(self, c, args, mid):
        m = re.match(r"(\w+)", args)
        if not m:
            return
        ch = m.group(1)
        if ch == "secret":
            c.send(f"JOINFAILED {ch}\tPermission denied")
            return
        with self.lock:
            members = self.channels.setdefault(ch, set())
            members.add(c.name)
            c.channels.add(ch)
            c.send(f"JOIN {ch}")
            for o in self.online.values():
                if ch in o.channels:
                    o.send(f"JOINED {ch} {c.name}")
            c.send(f"CHANNELTOPIC {ch} admin")
            c.send(f"CLIENTS {ch} {' '.join(sorted(members))}")

    def do_LEAVE(self, c, args, mid):
        ch = args.strip()
        with self.lock:
            for o in self.online.values():
                if ch in o.channels:
                    o.send(f"LEFT {ch} {c.name}")
            self.channels.get(ch, set()).discard(c.name)
            c.channels.discard(ch)

    def _say(self, c, args, kind):
        m = re.match(r"(\w+) (.+)", args)
        if not m:
            return
        ch, text = m.group(1), m.group(2).strip()[:257]
        if ch not in c.channels:
            return
        for o in self.online.values():
            if ch in o.channels:
                o.send(f"{kind} {ch} {c.name} {text}")

    def do_SAY(self, c, args, mid):
        self._say(c, args, "SAID")

    def do_SAYEX(self, c, args, mid):
        self._say(c, args, "SAIDEX")

    def do_SAYPRIVATE(self, c, args, mid):
        m = re.match(r"(\S+) (.+)", args)
        if not m:
            return
        to, text = m.groups()
        o = self.online.get(to)
        if o:
            o.send(f"SAIDPRIVATE {c.name} {text}")
        c.send(f"SAYPRIVATE {to} {text}")

    def _friendlist(self, name):
        c = self.online.get(name)
        if c:
            c.send("\n".join(["FRIENDLISTBEGIN"] + [f"FRIENDLIST userName={f}" for f in sorted(self.friends[name])]
                             + ["FRIENDLISTEND"]))

    def _requestlist(self, name):
        c = self.online.get(name)
        if c:
            c.send("\n".join(["FRIENDREQUESTLISTBEGIN"]
                             + [f"FRIENDREQUESTLIST userName={f}" for f in sorted(self.requests[name])]
                             + ["FRIENDREQUESTLISTEND"]))

    def do_FRIENDLIST(self, c, args, mid):
        self._friendlist(c.name)

    def do_FRIENDREQUESTLIST(self, c, args, mid):
        self._requestlist(c.name)

    def _target(self, args):
        k, _, v = args.partition("=")
        return v.strip() if k == "userName" and v.strip() in self.users else None

    def do_FRIENDREQUEST(self, c, args, mid):
        t = self._target(args)
        if t and t != c.name and t not in self.friends[c.name]:
            self.requests[t].add(c.name)
            self._requestlist(t)

    def do_ACCEPTFRIENDREQUEST(self, c, args, mid):
        t = self._target(args)
        if t and t in self.requests[c.name]:
            self.requests[c.name].discard(t)
            self.friends[c.name].add(t)
            self.friends[t].add(c.name)
            self._friendlist(c.name)
            self._requestlist(c.name)
            self._friendlist(t)

    def do_DECLINEFRIENDREQUEST(self, c, args, mid):
        t = self._target(args)
        if t:
            self.requests[c.name].discard(t)
            self._requestlist(c.name)

    def do_UNFRIEND(self, c, args, mid):
        t = self._target(args)
        if t:
            self.friends[c.name].discard(t)
            self.friends[t].discard(c.name)
            self._friendlist(c.name)
            self._friendlist(t)


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--port", type=int, default=8200)
    ap.add_argument("--cert")
    ap.add_argument("--key")
    a = ap.parse_args()
    s = FakeServer(port=a.port, certfile=a.cert, keyfile=a.key)
    print(f"fake Teiserver on 127.0.0.1:{s.port} (users alice/alice, bob/bob, carol/carol); Ctrl+C to stop")
    try:
        while True:
            time.sleep(1)
    except KeyboardInterrupt:
        s.close()


if __name__ == "__main__":
    main()
