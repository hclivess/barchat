"""Drive barchat's fake Teiserver (../../tests/fake_server.py) for the Rust tests.

Starts a FakeServer on 127.0.0.1 (a free port, optionally with a TLS certificate), prints
`PORT <n>`, then answers one JSON line per command read from stdin:
    logins            -> [[user, lobby, lobby_hash], ...]
    log               -> [[who, line], ...]  every line the server received
    clearlog
    kick <user>       -> simulate a network drop for that user
    members <channel> -> sorted member names
    online            -> sorted names of logged-in users
    lobbies a,b,...   -> the lobby names the server sends every player's status to
    close
Local only; nothing here talks to a real server.
"""
import json
import pathlib
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tests"))
from fake_server import FakeServer  # noqa: E402


def main():
    cert = sys.argv[1] if len(sys.argv) > 2 else None
    key = sys.argv[2] if len(sys.argv) > 2 else None
    s = FakeServer(port=0, certfile=cert, keyfile=key)
    print(f"PORT {s.port}", flush=True)
    for raw in sys.stdin:
        cmd, _, arg = raw.strip().partition(" ")
        with s.lock:
            if cmd == "logins":
                out = [list(x) for x in s.logins]
            elif cmd == "log":
                out = [list(x) for x in s.log]
            elif cmd == "clearlog":
                s.log.clear()
                out = True
            elif cmd == "kick":
                s.kick(arg)
                out = True
            elif cmd == "members":
                out = sorted(s.channels.get(arg, set()))
            elif cmd == "online":
                out = sorted(s.online)
            elif cmd == "lobbies":
                s.status_lobbies = tuple(arg.split(","))
                out = True
            elif cmd == "close":
                print("true", flush=True)
                break
            else:
                out = None
        print(json.dumps(out), flush=True)
    s.close()


if __name__ == "__main__":
    main()
