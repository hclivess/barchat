"""What the client knows: users and their presence, channels, private chats, friends, unread counts.

Fed one protocol Message at a time from the GUI thread (single-threaded, no locks needed).
`apply` returns the names of the views that changed so the GUI redraws only those.
"""
from __future__ import annotations

import time
from dataclasses import dataclass, field

from .protocol import Message, Status, kv


@dataclass
class User:
    name: str
    country: str = "??"
    user_id: str = ""
    lobby_client: str = ""
    status: Status = field(default_factory=Status)
    battle: str | None = None  # battle room id the user sits in, if any


@dataclass
class Line:
    ts: float
    who: str      # sender name, or "" for a system line
    text: str
    kind: str = "say"  # say | ex | sys


@dataclass
class Channel:
    name: str
    members: set[str] = field(default_factory=set)
    topic: str = ""
    lines: list[Line] = field(default_factory=list)


MAX_LINES = 2000  # per conversation, oldest dropped: memory stays bounded however long it runs


def _push(lines: list[Line], line: Line) -> None:
    lines.append(line)
    if len(lines) > MAX_LINES:
        del lines[: len(lines) - MAX_LINES]


class ChatState:
    def __init__(self) -> None:
        self.me: str | None = None
        self.logged_in = False
        self.login_done = False          # LOGININFOEND seen
        self.denied: str | None = None
        self.queued = False
        self.agreement: list[str] = []
        self.users: dict[str, User] = {}
        self.channels: dict[str, Channel] = {}      # joined
        self.channel_list: dict[str, int] = {}      # from CHANNELS: name -> member count
        self._channel_list_new: dict[str, int] | None = None
        self.wanted: list[str] = []                 # channels to rejoin after a reconnect
        self.pms: dict[str, list[Line]] = {}
        self.friends: set[str] = set()
        self._friends_new: set[str] | None = None
        self.requests: set[str] = set()
        self._requests_new: set[str] | None = None
        self.unread: dict[str, int] = {}            # "#chan" / "@user" -> count
        self.active: str | None = None              # the conversation on screen
        self.server: list[Line] = []                # MOTD, SERVERMSG, errors

    # ------------------------------------------------------------ helpers
    def sys(self, text: str) -> None:
        _push(self.server, Line(time.time(), "", text, "sys"))

    def presence(self, name: str) -> str:
        """offline | online | away | in battle room | in game."""
        u = self.users.get(name)
        if u is None:
            return "offline"
        if u.status.in_game:
            return "in game"
        if u.battle is not None:
            return "in battle room"
        if u.status.away:
            return "away"
        return "online"

    def set_active(self, key: str | None) -> None:
        self.active = key
        if key:
            self.unread.pop(key, None)

    def _bump(self, key: str) -> None:
        if key != self.active:
            self.unread[key] = self.unread.get(key, 0) + 1

    def connection_lost(self) -> None:
        """Everything the server told us about who is online is void until it tells us again."""
        self.logged_in = self.login_done = False
        self.queued = False
        self.users.clear()
        for ch in self.channels.values():
            ch.members.clear()
            _push(ch.lines, Line(time.time(), "", "connection lost, will rejoin", "sys"))
        # channels stay (with their history) and are rejoined from `wanted` after the next login

    def pm_lines(self, user: str) -> list[Line]:
        return self.pms.setdefault(user, [])

    # ------------------------------------------------------------ the protocol
    def apply(self, m: Message) -> set[str]:
        h = getattr(self, "_on_" + m.cmd.replace(".", "_"), None)
        if h is None:
            return set()
        return h(m) or set()

    def _on_TASSERVER(self, m):
        self.sys(f"connected ({m.args})")
        return {"server"}

    def _on_ACCEPTED(self, m):
        self.me = m.args.strip()
        self.logged_in, self.denied, self.queued = True, None, False
        self.sys(f"logged in as {self.me}")
        return {"server", "login"}

    def _on_DENIED(self, m):
        self.denied = m.args or "login denied"
        self.sys(f"login denied: {self.denied}")
        return {"server", "login"}

    def _on_QUEUED(self, m):
        self.queued = True
        self.sys("login queued by the server, waiting...")
        return {"server", "login"}

    def _on_AGREEMENT(self, m):
        self.agreement.append(m.args)

    def _on_AGREEMENTEND(self, m):
        self.denied = ("account not verified: accept the user agreement and verify the account "
                       "in the official BAR client or website first")
        self.sys(self.denied)
        return {"server", "login"}

    def _on_MOTD(self, m):
        self.sys(m.args)
        return {"server"}

    def _on_SERVERMSG(self, m):
        self.sys(m.args)
        return {"server"}

    def _on_s_system_disconnect(self, m):
        self.sys(f"server disconnected us: {m.args}")
        return {"server"}

    def _on_s_system_shutdown(self, m):
        self.sys("server is shutting down")
        return {"server"}

    def _on_NO(self, m):
        self.sys(f"server refused: {m.args}")
        return {"server"}

    def _on_ADDUSER(self, m):
        name, country, uid, rest = m.split(4)
        u = self.users.get(name) or User(name)
        u.country, u.user_id, u.lobby_client = country, uid, rest
        self.users[name] = u
        return {"users"}

    def _on_REMOVEUSER(self, m):
        name = m.args.split(" ")[0]
        self.users.pop(name, None)
        return {"users"}

    def _on_CLIENTSTATUS(self, m):
        name, status = m.split(2)
        u = self.users.setdefault(name, User(name))
        try:
            u.status = Status.parse(status)
        except ValueError:
            return set()
        return {"users"}

    def _on_JOINEDBATTLE(self, m):
        bid, name, _ = m.split(3)
        if name in self.users:
            self.users[name].battle = bid
            return {"users"}

    def _on_LEFTBATTLE(self, m):
        bid, name = m.split(2)
        u = self.users.get(name.strip())
        if u and u.battle == bid:
            u.battle = None
            return {"users"}

    def _on_LOGININFOEND(self, m):
        self.login_done = True
        return {"login", "users"}

    # channels
    def _on_CHANNELS(self, m):
        self._channel_list_new = {}

    def _on_CHANNEL(self, m):
        name, count, _ = m.split(3)
        target = self._channel_list_new if self._channel_list_new is not None else self.channel_list
        try:
            target[name] = int(count)
        except ValueError:
            target[name] = 0

    def _on_ENDOFCHANNELS(self, m):
        if self._channel_list_new is not None:
            self.channel_list, self._channel_list_new = self._channel_list_new, None
        return {"channels"}

    def _on_JOIN(self, m):
        name = m.args.strip()
        ch = self.channels.setdefault(name, Channel(name))
        _push(ch.lines, Line(time.time(), "", f"joined #{name}", "sys"))
        if name not in self.wanted:
            self.wanted.append(name)
        return {"joined", "chan:" + name}

    def _on_JOINFAILED(self, m):
        name, _, reason = m.args.partition("\t")
        if name in self.wanted:
            self.wanted.remove(name)
        self.sys(f"could not join #{name}: {reason}")
        return {"server", "joined"}

    def _on_JOINED(self, m):
        name, user = m.split(2)
        ch = self.channels.get(name)
        if ch:
            ch.members.add(user)
            return {"chan:" + name, "members:" + name}

    def _on_LEFT(self, m):
        name, user, _ = m.split(3)
        if user == self.me:
            self.channels.pop(name, None)
            return {"joined"}
        ch = self.channels.get(name)
        if ch:
            ch.members.discard(user)
            return {"members:" + name}

    def _on_CLIENTS(self, m):
        name, _, members = m.args.partition(" ")
        ch = self.channels.get(name)
        if ch:
            ch.members.update(x for x in members.split(" ") if x)
            return {"members:" + name}

    def _on_CHANNELTOPIC(self, m):
        name, _, rest = m.args.partition(" ")
        ch = self.channels.get(name)
        if ch:
            ch.topic = rest
            return {"chan:" + name}

    def _said(self, m, kind):
        name, user, text = m.split(3)
        ch = self.channels.get(name)
        if ch is None:
            return set()
        _push(ch.lines, Line(time.time(), user, text, kind))
        if user != self.me:
            self._bump("#" + name)
        return {"chan:" + name, "unread"}

    def _on_SAID(self, m):
        return self._said(m, "say")

    def _on_SAIDEX(self, m):
        return self._said(m, "ex")

    # private messages
    def _on_SAYPRIVATE(self, m):
        """The server echoes what we sent (spring_in.ex SAYPRIVATE -> reply :sent_direct_message)."""
        to, text = m.split(2)
        _push(self.pm_lines(to), Line(time.time(), self.me or "me", text))
        return {"pm:" + to, "pms"}

    def _on_SAIDPRIVATE(self, m):
        frm, text = m.split(2)
        _push(self.pm_lines(frm), Line(time.time(), frm, text))
        self._bump("@" + frm)
        return {"pm:" + frm, "pms", "unread"}

    # friends: the server re-sends the whole list whenever it changes (spring_tcp_server user_updated)
    def _on_FRIENDLISTBEGIN(self, m):
        self._friends_new = set()

    def _on_FRIENDLIST(self, m):
        name = kv(m.args).get("userName")
        if name:
            (self._friends_new if self._friends_new is not None else self.friends).add(name)

    def _on_FRIENDLISTEND(self, m):
        if self._friends_new is not None:
            self.friends, self._friends_new = self._friends_new, None
        return {"users"}

    def _on_FRIENDREQUESTLISTBEGIN(self, m):
        self._requests_new = set()

    def _on_FRIENDREQUESTLIST(self, m):
        name = kv(m.args).get("userName")
        if name:
            (self._requests_new if self._requests_new is not None else self.requests).add(name)

    def _on_FRIENDREQUESTLISTEND(self, m):
        if self._requests_new is not None:
            new = self._requests_new - self.requests
            self.requests, self._requests_new = self._requests_new, None
            for n in sorted(new):
                self.sys(f"friend request from {n}")
        return {"users", "requests", "server"}
