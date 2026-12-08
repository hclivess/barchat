"""The connection: one background thread per session that connects, logs in, reads lines, sends
queued commands within the server's rate limit, keeps the link alive with PING and reconnects
after a drop. Everything it learns goes into a queue that the GUI thread drains (Session.pump).

Server rules followed (teiserver, read 2026-12-08):
- 200 commands a minute per connection, else "Flood protection" and a disconnect
  (teiserver_configs.ex "teiserver.Spring rate limit per minute", spring_tcp_server.ex flood_protect?).
  We send at most SEND_PER_MIN.
- The server drops a connection silent for 120 s (config.exs heartbeat_timeout); Chobby PINGs
  every 30 s (interface_shared.lua SafeUpdate). We do the same.
- 3 login attempts per refresh window ("system.Login limit count", login.ex login_flood_check):
  reconnects back off from 15 s (Chobby's reconnectionDelay) and never retry a DENIED login.
- Logging in where you are already logged in disconnects the other session (login.ex
  "Already logged in").
"""
from __future__ import annotations

import queue
import socket
import ssl
import threading
import time
from dataclasses import dataclass

from . import CLIENT_NAME
from .protocol import (Message, cmd_friend, cmd_join, cmd_leave, cmd_login, cmd_say, cmd_sayex,
                       cmd_sayprivate, parse_line)
from .state import ChatState

DEFAULT_HOST = "server4.beyondallreason.info"  # BAR launcher config.json / chobby_config.json
DEFAULT_PORT = 8200

SEND_PER_MIN = 120          # below the server's 200
SEND_BURST = 20
PING_EVERY = 30.0           # seconds without sending anything
DEAD_AFTER = 75.0           # seconds without receiving anything after a PING -> treat as dropped
BACKOFF_FIRST = 15.0
BACKOFF_MAX = 300.0


@dataclass
class Settings:
    host: str = DEFAULT_HOST
    port: int = DEFAULT_PORT
    tls: str = "none"            # none | stls (upgrade on the same port) | tls (direct TLS port)
    cafile: str | None = None    # extra CA to trust (tests use a self-signed one)
    ping_every: float = PING_EVERY
    dead_after: float = DEAD_AFTER
    backoff_first: float = BACKOFF_FIRST
    backoff_max: float = BACKOFF_MAX
    connect_timeout: float = 15.0


class Connection(threading.Thread):
    """Events put on `events`: ("status", text), ("connected",), ("line", Message), ("dropped", reason),
    ("stopped",)."""

    def __init__(self, settings: Settings, user: str, pw_hash: str, install_id: str,
                 events: queue.Queue, client_name: str = CLIENT_NAME):
        super().__init__(daemon=True, name="barchat-conn")
        self.s = settings
        self.user, self._pw_hash, self.install_id = user, pw_hash, install_id
        self.client_name = client_name
        self.events = events
        self._out: queue.Queue[str] = queue.Queue()
        self._halt = threading.Event()
        self._sock: socket.socket | None = None
        self._sock_lock = threading.Lock()
        self.denied = False
        self.pings_sent = 0

    # -------------------------------------------------- API used from the GUI thread
    def send(self, line: str) -> None:
        self._out.put(line)

    def stop(self) -> None:
        self._halt.set()
        self._out.put("EXIT")
        self._close()

    def drop_now(self) -> None:
        """Test hook / menu item: close the socket as if the network failed."""
        self._close()

    # -------------------------------------------------- thread
    def run(self) -> None:
        backoff = self.s.backoff_first
        while not self._halt.is_set():
            ok_login = False
            try:
                ok_login = self._session()
            except (OSError, ssl.SSLError, ConnectionError) as e:
                self.events.put(("dropped", f"{type(e).__name__}: {e}"))
            else:
                self.events.put(("dropped", "connection closed"))
            finally:
                self._close()
            if self._halt.is_set() or self.denied:
                break
            if ok_login:
                backoff = self.s.backoff_first
            self.events.put(("status", f"reconnecting in {backoff:.0f} s"))
            if self._halt.wait(backoff):
                break
            backoff = min(backoff * 2, self.s.backoff_max)
        self.events.put(("stopped",))

    def _close(self) -> None:
        with self._sock_lock:
            sock, self._sock = self._sock, None
        if sock is not None:
            try:
                sock.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            sock.close()

    def _tls_context(self) -> ssl.SSLContext:
        ctx = ssl.create_default_context()
        if self.s.cafile:
            ctx.load_verify_locations(self.s.cafile)
        return ctx

    def _session(self) -> bool:
        """One connection from connect to drop. Returns True if the login was accepted."""
        self.events.put(("status", f"connecting to {self.s.host}:{self.s.port} ({self.s.tls})"))
        raw = socket.create_connection((self.s.host, self.s.port), timeout=self.s.connect_timeout)
        sock = raw
        with self._sock_lock:
            self._sock = raw  # so _close() always has it, whatever fails next
        if self.s.tls == "tls":
            sock = self._tls_context().wrap_socket(raw, server_hostname=self.s.host)
        with self._sock_lock:
            self._sock = sock
        reader = _LineReader(sock)
        greeting = reader.readline(self.s.connect_timeout)
        if greeting is None or not greeting.startswith("TASSERVER"):
            raise ConnectionError(f"unexpected greeting: {greeting!r}")
        if self.s.tls == "stls":
            sock.sendall(b"STLS\n")
            reply = reader.readline(self.s.connect_timeout)
            if reply is None or not reply.startswith("OK"):
                raise ConnectionError(f"server refused STLS: {reply!r}")
            sock = self._tls_context().wrap_socket(raw, server_hostname=self.s.host)
            with self._sock_lock:
                self._sock = sock
            reader = _LineReader(sock)
            greeting = reader.readline(self.s.connect_timeout)  # the server greets again after the upgrade
            if greeting is None or not greeting.startswith("TASSERVER"):
                raise ConnectionError(f"unexpected greeting after STLS: {greeting!r}")
        self.events.put(("connected",))
        self.events.put(("line", parse_line(greeting)))

        # drop anything queued for the previous connection: it was meant for a session that is gone
        while True:
            try:
                self._out.get_nowait()
            except queue.Empty:
                break
        sock.sendall((cmd_login(self.user, self._pw_hash, self.client_name, self.install_id) + "\n").encode())

        tokens, last_fill = float(SEND_BURST), time.monotonic()
        last_send = last_recv = time.monotonic()
        accepted = False
        while not self._halt.is_set():
            now = time.monotonic()
            # receive
            for line in reader.lines(0.1):
                last_recv = time.monotonic()
                m = parse_line(line)
                if m is None:
                    continue
                if m.cmd == "ACCEPTED":
                    accepted = True
                elif m.cmd in ("DENIED", "AGREEMENTEND"):
                    self.denied = True
                self.events.put(("line", m))
            if reader.closed:
                return accepted
            if self.denied:
                self._close()
                return accepted
            # send, rate limited
            tokens = min(SEND_BURST, tokens + (now - last_fill) * SEND_PER_MIN / 60.0)
            last_fill = now
            while tokens >= 1:
                try:
                    line = self._out.get_nowait()
                except queue.Empty:
                    break
                sock.sendall((line + "\n").encode("utf-8"))
                tokens -= 1
                last_send = time.monotonic()
            # keepalive
            if time.monotonic() - last_send >= self.s.ping_every and tokens >= 1:
                sock.sendall(b"PING\n")
                self.pings_sent += 1
                tokens -= 1
                last_send = time.monotonic()
            if time.monotonic() - last_recv > self.s.dead_after:
                raise ConnectionError(f"no reply from the server for {self.s.dead_after:.0f} s")
        return accepted


class _LineReader:
    def __init__(self, sock: socket.socket):
        self.sock, self.buf, self.closed = sock, b"", False

    def lines(self, timeout: float) -> list[str]:
        self.sock.settimeout(timeout)
        try:
            data = self.sock.recv(65536)
        except (socket.timeout, TimeoutError):
            return []
        except ssl.SSLWantReadError:
            return []
        except OSError:
            self.closed = True
            return []
        if not data:
            self.closed = True
            return []
        self.buf += data
        *done, self.buf = self.buf.split(b"\n")
        return [d.decode("utf-8", "replace").rstrip("\r") for d in done]

    def readline(self, timeout: float) -> str | None:
        deadline = time.monotonic() + timeout
        while b"\n" not in self.buf:
            if self.closed or time.monotonic() > deadline:
                return None
            # read one byte at a time before a TLS upgrade, so nothing after the line is swallowed
            self.sock.settimeout(max(0.05, deadline - time.monotonic()))
            try:
                b = self.sock.recv(1)
            except (socket.timeout, TimeoutError):
                continue
            if not b:
                self.closed = True
                return None
            self.buf += b
        line, self.buf = self.buf.split(b"\n", 1)
        return line.decode("utf-8", "replace").rstrip("\r")


class Session:
    """A login session: the connection thread plus the ChatState it feeds. Headless; the GUI and
    the tests both drive it through pump()."""

    def __init__(self, settings: Settings, user: str, pw_hash: str, install_id: str,
                 client_name: str = CLIENT_NAME):
        self.settings = settings
        self.events: queue.Queue = queue.Queue()
        self.state = ChatState()
        self.status = "idle"
        self.conn = Connection(settings, user, pw_hash, install_id, self.events, client_name)

    def start(self) -> None:
        self.conn.start()

    def stop(self) -> None:
        self.conn.stop()

    def send(self, line: str | list[str]) -> None:
        for one in [line] if isinstance(line, str) else line:
            self.conn.send(one)

    # -------------------------------------------------- user actions
    def join(self, channel: str) -> None:
        self.send(cmd_join(channel))

    def leave(self, channel: str) -> None:
        channel = channel.lstrip("#")
        if channel in self.state.wanted:
            self.state.wanted.remove(channel)
        self.send(cmd_leave(channel))

    def say(self, channel: str, text: str) -> None:
        if text.startswith("/me "):
            self.send(cmd_sayex(channel, text[4:]))
        else:
            self.send(cmd_say(channel, text))

    def pm(self, user: str, text: str) -> None:
        self.state.pm_lines(user)
        self.send(cmd_sayprivate(user, text))

    def friend(self, verb: str, user: str) -> None:
        self.send(cmd_friend(verb, user))
        if verb in ("ACCEPTFRIENDREQUEST", "DECLINEFRIENDREQUEST"):
            self.state.requests.discard(user)

    def pump(self, max_items: int = 500) -> set[str]:
        """Apply what the connection received. Returns the views that changed."""
        changed: set[str] = set()
        for _ in range(max_items):
            try:
                ev = self.events.get_nowait()
            except queue.Empty:
                break
            kind = ev[0]
            if kind == "line":
                m: Message = ev[1]
                changed |= self.state.apply(m)
                if m.cmd == "LOGININFOEND":
                    self._after_login()
            elif kind == "status":
                self.status = ev[1]
                changed.add("status")
            elif kind == "connected":
                self.status = "connected, logging in"
                changed.add("status")
            elif kind == "dropped":
                if self.state.logged_in or self.state.channels:
                    self.state.connection_lost()
                self.state.sys(f"disconnected: {ev[1]}")
                self.status = "disconnected"
                changed |= {"status", "server", "users", "joined"}
            elif kind == "stopped":
                self.status = "offline" if not self.state.denied else "login denied"
                changed.add("status")
        return changed

    def _after_login(self) -> None:
        self.status = f"online as {self.state.me}"
        self.send(["FRIENDLIST", "FRIENDREQUESTLIST", "CHANNELS"])
        for ch in list(self.state.wanted):  # rejoin after a reconnect
            self.send(cmd_join(ch))

    def wait_for(self, predicate, timeout: float = 5.0, step: float = 0.02) -> bool:
        """Headless helper (tests, scripts): pump until predicate(state) is true."""
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            self.pump()
            if predicate(self.state):
                return True
            time.sleep(step)
        self.pump()
        return bool(predicate(self.state))
