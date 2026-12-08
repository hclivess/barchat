"""SpringRTS lobby protocol as spoken by Teiserver: line framing, parsing and command building.

Pure functions only (no sockets), so everything here is unit-tested directly.

Sources (read 2026-12-08):
- teiserver lib/teiserver/protocols/spring/spring_in.ex   (what the server accepts)
- teiserver lib/teiserver/protocols/spring/spring_out.ex  (what the server sends)
- teiserver lib/teiserver/protocols/spring/spring.ex      (CLIENTSTATUS bit layout)
- BYAR-Chobby libs/liblobby/lobby/interface.lua           (how the official client logs in)
"""
from __future__ import annotations

import base64
import hashlib
import re
from dataclasses import dataclass

# Teiserver's SAY handler keeps at most 257 characters (String.slice(0..256)); we split before that.
MAX_MESSAGE = 256

_MSG_ID = re.compile(r"^#(\d+) ")


def password_hash(password: str) -> str:
    """The lobby protocol's password form: base64(md5(password)). Teiserver: Login.try_md5_login."""
    return base64.b64encode(hashlib.md5(password.encode("utf-8")).digest()).decode("ascii")


def clean_text(text: str) -> str:
    """No CR/LF/tab may reach the wire: a newline inside a message would start a new command."""
    return re.sub(r"[\r\n\t]+", " ", text).strip()


def split_message(text: str, limit: int = MAX_MESSAGE) -> list[str]:
    text = clean_text(text)
    parts = []
    while len(text) > limit:
        cut = text.rfind(" ", 0, limit)
        if cut <= 0:
            cut = limit
        parts.append(text[:cut].rstrip())
        text = text[cut:].lstrip()
    if text:
        parts.append(text)
    return parts


def check_token(value: str, what: str) -> str:
    """Usernames and channel names are single tokens on the wire."""
    if not value or re.search(r"\s", value):
        raise ValueError(f"{what} must be non-empty and contain no spaces")
    return value


# ---------------------------------------------------------------- outgoing

def cmd_login(user: str, pw_hash: str, client_name: str, install_id: str) -> str:
    """LOGIN userName password cpu localIP {lobbyNameAndVersion [\\t userID]}.

    Teiserver regex: ^(\\S+) (\\S+) (0) ([0-9\\.\\*]+) ([^\\t]+)?\\t?([^\\t]+)?\\t?([^\\t]+)?
    It refuses a login whose second tab field (lobby_hash / userID) is empty or "0 0"
    (Login.try_md5_login: "LobbyHash/UserID missing in login"). Chobby sends hashes of the
    machine's MAC address and system info there; barchat sends a random per-install id instead,
    which identifies this installation and nothing about the hardware.
    """
    check_token(user, "username")
    return f"LOGIN {user} {pw_hash} 0 * {clean_text(client_name)}\t{clean_text(install_id)}"


def cmd_join(channel: str) -> str:
    return f"JOIN {check_token(channel.lstrip('#'), 'channel')}"


def cmd_leave(channel: str) -> str:
    return f"LEAVE {check_token(channel.lstrip('#'), 'channel')}"


def cmd_say(channel: str, text: str) -> list[str]:
    channel = check_token(channel.lstrip("#"), "channel")
    return [f"SAY {channel} {p}" for p in split_message(text)]


def cmd_sayex(channel: str, text: str) -> list[str]:
    channel = check_token(channel.lstrip("#"), "channel")
    return [f"SAYEX {channel} {p}" for p in split_message(text)]


def cmd_sayprivate(user: str, text: str) -> list[str]:
    check_token(user, "username")
    return [f"SAYPRIVATE {user} {p}" for p in split_message(text)]


def cmd_friend(verb: str, user: str) -> str:
    """FRIENDREQUEST / ACCEPTFRIENDREQUEST / DECLINEFRIENDREQUEST / UNFRIEND userName=<name>."""
    assert verb in ("FRIENDREQUEST", "ACCEPTFRIENDREQUEST", "DECLINEFRIENDREQUEST", "UNFRIEND")
    return f"{verb} userName={check_token(user, 'username')}"


# ---------------------------------------------------------------- incoming

@dataclass
class Status:
    """CLIENTSTATUS bits (teiserver spring.ex create_client_status):
    b0 in game, b1 away, b2..b4 rank, b5 moderator, b6 bot."""
    in_game: bool = False
    away: bool = False
    rank: int = 0
    moderator: bool = False
    bot: bool = False

    @classmethod
    def parse(cls, value: str | int) -> "Status":
        v = int(value)
        return cls(bool(v & 1), bool(v & 2), (v >> 2) & 7, bool(v & 32), bool(v & 64))

    def encode(self) -> int:
        return (int(self.in_game) | int(self.away) << 1 | (self.rank & 7) << 2
                | int(self.moderator) << 5 | int(self.bot) << 6)


@dataclass
class Message:
    cmd: str
    args: str
    msg_id: int | None = None

    def split(self, n: int) -> list[str]:
        """The first n-1 space-separated words, then the rest (which may contain spaces)."""
        parts = self.args.split(" ", n - 1) if self.args else []
        return parts + [""] * (n - len(parts))


def parse_line(line: str) -> Message | None:
    line = line.rstrip("\r\n")
    if not line:
        return None
    msg_id = None
    m = _MSG_ID.match(line)
    if m:
        msg_id = int(m.group(1))
        line = line[m.end():]
    cmd, _, args = line.partition(" ")
    return Message(cmd, args, msg_id)


def kv(args: str) -> dict[str, str]:
    """'userName=foo\\tother=bar' -> dict (FRIENDLIST and friends use this form)."""
    out = {}
    for part in re.split(r"[\t ]", args):
        k, sep, v = part.partition("=")
        if sep:
            out[k] = v
    return out
