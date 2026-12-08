"""Automated tests: protocol unit tests, then full sessions against tests/fake_server.py.

Run:  python -m unittest discover -s tests -v      (from the barchat folder)
Nothing here connects to the real BAR server.
"""
from __future__ import annotations

import os
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))
sys.path.insert(0, str(ROOT / "tests"))

_tmp_home = tempfile.mkdtemp(prefix="barchat-test-")
os.environ["BARCHAT_HOME"] = _tmp_home  # never touch the real %APPDATA%\barchat

from barchat import CLIENT_NAME, store  # noqa: E402
from barchat.client import Session, Settings  # noqa: E402
from barchat.protocol import (Status, cmd_login, cmd_say, cmd_sayprivate, parse_line,  # noqa: E402
                              password_hash, split_message)
from fake_server import FakeServer  # noqa: E402

FAST = dict(ping_every=0.5, dead_after=5.0, backoff_first=0.3, backoff_max=1.0, connect_timeout=3.0)


def session(server, user, pw=None, client_name=None, **kw):
    s = Session(Settings(host="127.0.0.1", port=server.port, **{**FAST, **kw}), user,
                password_hash(pw if pw is not None else user), "barchat-test-" + user,
                **({"client_name": client_name} if client_name else {}))
    s.start()
    return s


class ProtocolTests(unittest.TestCase):
    def test_password_hash_is_base64_md5(self):
        # md5("alice") = 6384e2b2184bcbf58eccf10ca7a6563c
        self.assertEqual(password_hash("alice"), "Y4TishhLy/WOzPEMp6ZWPA==")

    def test_login_line_matches_teiserver_regex(self):
        import re
        line = cmd_login("alice", password_hash("pw"), CLIENT_NAME, "barchat-abc")
        m = re.match(r"^(\S+) (\S+) (0) ([0-9\.\*]+) ([^\t]+)?\t?([^\t]+)?\t?([^\t]+)?",
                     line[len("LOGIN "):])
        self.assertIsNotNone(m)
        self.assertEqual(m.group(5), "barchat 0.1")
        self.assertEqual(m.group(6), "barchat-abc")

    def test_status_bits(self):
        st = Status.parse(1 | 2 | (5 << 2) | 32 | 64)
        self.assertEqual((st.in_game, st.away, st.rank, st.moderator, st.bot), (True, True, 5, True, True))
        self.assertEqual(Status.parse(st.encode()), st)
        self.assertFalse(Status.parse("0").in_game)

    def test_parse_line_with_msg_id(self):
        m = parse_line("#12 SAID main bob hello there\r\n")
        self.assertEqual((m.msg_id, m.cmd), (12, "SAID"))
        self.assertEqual(m.split(3), ["main", "bob", "hello there"])

    def test_no_command_injection(self):
        lines = cmd_say("main", "hi\nSAYPRIVATE bob pwned")
        self.assertEqual(len(lines), 1)
        self.assertNotIn("\n", lines[0])
        with self.assertRaises(ValueError):
            cmd_sayprivate("bob x", "hi")

    def test_split_long_message(self):
        parts = split_message("word " * 200)
        self.assertTrue(all(len(p) <= 256 for p in parts))
        self.assertEqual(" ".join(parts), ("word " * 200).strip())


class SessionTests(unittest.TestCase):
    def setUp(self):
        self.server = FakeServer()
        self.sessions = []

    def tearDown(self):
        for s in self.sessions:
            s.stop()
        self.server.close()

    def open(self, user, pw=None, **kw):
        s = session(self.server, user, pw, **kw)
        self.sessions.append(s)
        return s

    def test_login_identifies_honestly_and_never_sends_password(self):
        a = self.open("alice")
        self.assertTrue(a.wait_for(lambda st: st.login_done))
        self.assertTrue(a.wait_for(lambda st: st.channel_list))  # the post-login requests were answered
        self.assertEqual(a.state.me, "alice")
        user, lobby, lobby_hash = self.server.logins[-1]
        self.assertEqual((user, lobby), ("alice", "barchat 0.1"))
        self.assertEqual(lobby_hash, "barchat-test-alice")
        sent = "\n".join(line for _, line in self.server.log)
        login = next(line for _, line in self.server.log if line.startswith("LOGIN"))
        self.assertEqual(login.split(" ")[2], password_hash("alice"))  # only the hash goes on the wire
        self.assertIn("FRIENDLIST", sent)
        self.assertIn("CHANNELS", sent)

    def test_wrong_password_is_denied_and_not_retried(self):
        a = self.open("alice", pw="wrong")
        self.assertTrue(a.wait_for(lambda st: st.denied))
        self.assertIn("Invalid password", a.state.denied)
        time.sleep(1.5)  # longer than the test backoff: a retry would show up as a second login
        a.pump()
        self.assertEqual(len([x for x in self.server.logins if x[0] == "alice"]), 1)
        self.assertFalse(a.conn.is_alive())
        self.assertFalse(any("wrong" in line for _, line in self.server.log))  # plain password never sent

    def test_channels_unread_and_chat(self):
        a, b = self.open("alice"), self.open("bob")
        self.assertTrue(a.wait_for(lambda st: st.login_done))
        self.assertTrue(b.wait_for(lambda st: st.login_done))
        self.assertTrue(a.wait_for(lambda st: "main" in st.channel_list))
        a.join("main")
        b.join("main")
        self.assertTrue(a.wait_for(lambda st: "main" in st.channels and "bob" in st.channels["main"].members))
        a.state.set_active("server")
        b.say("main", "hello alice")
        self.assertTrue(a.wait_for(lambda st: st.unread.get("#main") == 1))
        self.assertEqual(a.state.channels["main"].lines[-1].text, "hello alice")
        a.state.set_active("#main")
        self.assertNotIn("#main", a.state.unread)
        a.say("main", "/me waves")
        self.assertTrue(b.wait_for(lambda st: any(ln.kind == "ex" and ln.text == "waves"
                                                  for ln in st.channels["main"].lines)))
        a.join("secret")
        self.assertTrue(a.wait_for(lambda st: any("could not join #secret" in ln.text for ln in st.server)))
        b.leave("main")
        self.assertTrue(a.wait_for(lambda st: "bob" not in st.channels["main"].members))
        self.assertTrue(b.wait_for(lambda st: "main" not in st.channels))
        self.assertNotIn("main", b.state.wanted)

    def test_private_messages(self):
        a, b = self.open("alice"), self.open("bob")
        for s in (a, b):
            self.assertTrue(s.wait_for(lambda st: st.login_done))
        b.pm("alice", "psst")
        self.assertTrue(a.wait_for(lambda st: st.unread.get("@bob") == 1))
        self.assertEqual(a.state.pms["bob"][-1].text, "psst")
        a.pm("bob", "hi back")
        self.assertTrue(a.wait_for(lambda st: st.pms["bob"][-1].who == "alice"))  # the server's echo
        self.assertTrue(b.wait_for(lambda st: st.pms.get("alice") and st.pms["alice"][-1].text == "hi back"))

    def test_friends_presence_and_requests(self):
        # teiserver tells only the lobbies it lists by name (skylobby...) other players' statuses
        a = self.open("alice", client_name="skylobby-barchat 0.1")
        self.assertTrue(a.wait_for(lambda st: st.login_done and "bob" in st.friends))
        self.assertEqual(a.state.presence("bob"), "offline")
        b = self.open("bob")
        self.assertTrue(a.wait_for(lambda st: st.presence("bob") == "online"))
        b.send("MYSTATUS 1")  # bob starts a game
        self.assertTrue(a.wait_for(lambda st: st.presence("bob") == "in game"))
        b.send("MYSTATUS 2")
        self.assertTrue(a.wait_for(lambda st: st.presence("bob") == "away"))
        c = self.open("carol")
        self.assertTrue(c.wait_for(lambda st: st.login_done))
        c.friend("FRIENDREQUEST", "alice")
        self.assertTrue(a.wait_for(lambda st: "carol" in st.requests))
        self.assertTrue(any("friend request from carol" in ln.text for ln in a.state.server))
        a.friend("ACCEPTFRIENDREQUEST", "carol")
        self.assertTrue(a.wait_for(lambda st: "carol" in st.friends and not st.requests))
        self.assertTrue(c.wait_for(lambda st: "alice" in st.friends))
        a.friend("UNFRIEND", "bob")
        self.assertTrue(a.wait_for(lambda st: "bob" not in st.friends))
        b.stop()
        self.assertTrue(a.wait_for(lambda st: st.presence("carol") == "online" and "bob" not in st.users))

    def test_ping_keepalive(self):
        a = self.open("alice")
        self.assertTrue(a.wait_for(lambda st: st.login_done))
        self.server.log.clear()
        time.sleep(1.6)  # ping_every is 0.5 s in the tests (30 s in the client)
        a.pump()
        pings = [line for who, line in self.server.log if who == "alice" and line == "PING"]
        self.assertGreaterEqual(len(pings), 2)
        self.assertGreaterEqual(a.conn.pings_sent, 2)

    def test_reconnect_rejoins_channels(self):
        a = self.open("alice")
        self.assertTrue(a.wait_for(lambda st: st.login_done))
        a.join("main")
        self.assertTrue(a.wait_for(lambda st: "main" in st.channels))
        a.say("main", "before")
        self.assertTrue(a.wait_for(lambda st: st.channels["main"].lines[-1].text == "before"))
        self.server.kick("alice")
        self.assertTrue(a.wait_for(lambda st: not st.logged_in, timeout=3))
        self.assertTrue(a.wait_for(lambda st: st.login_done and "alice" in self.server.channels["main"],
                                   timeout=6))
        self.assertEqual(len([x for x in self.server.logins if x[0] == "alice"]), 2)
        # history kept across the reconnect
        self.assertTrue(any(ln.text == "before" for ln in a.state.channels["main"].lines))

    def test_rate_limit_respected(self):
        """30 messages at once leave at the client's pace (burst 20, then 2 a second), under the server's 200/min."""
        a = self.open("alice")
        self.assertTrue(a.wait_for(lambda st: st.login_done))
        a.join("main")
        self.assertTrue(a.wait_for(lambda st: "main" in st.channels))
        t0 = time.monotonic()
        for i in range(30):
            a.say("main", f"m{i}")
        self.assertTrue(a.wait_for(lambda st: st.channels["main"].lines[-1].text == "m29", timeout=15))
        self.assertGreater(time.monotonic() - t0, 3.0)  # 20 burst, then 2 a second
        self.assertTrue(a.state.logged_in)


@unittest.skipUnless(shutil.which("openssl"), "openssl not found: TLS test skipped")
class TlsTests(unittest.TestCase):
    def test_stls_upgrade(self):
        d = Path(tempfile.mkdtemp(prefix="barchat-tls-"))
        cert, key = d / "cert.pem", d / "key.pem"
        subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
                        "-subj", "/CN=127.0.0.1", "-addext", "subjectAltName=IP:127.0.0.1",
                        "-keyout", str(key), "-out", str(cert)], check=True, capture_output=True)
        server = FakeServer(certfile=str(cert), keyfile=str(key))
        try:
            a = session(server, "alice", tls="stls", cafile=str(cert))
            self.assertTrue(a.wait_for(lambda st: st.login_done))
            self.assertIn("STLS", server.log[0][1])
            a.stop()
            # a server without TLS refuses STLS the way server4 does: we report it, no login sent
            plain = FakeServer()
            b = session(plain, "bob", tls="stls")
            self.assertTrue(b.wait_for(lambda st: any("refused STLS" in ln.text for ln in st.server), timeout=3))
            self.assertFalse(any(line.startswith("LOGIN") for _, line in plain.log))
            b.stop()
            plain.close()
        finally:
            server.close()


class StoreTests(unittest.TestCase):
    def test_config_has_no_secret_and_install_id_is_stable(self):
        cfg = store.load_config()
        cfg["password"] = "x"
        store.save_config(cfg)
        text = (Path(_tmp_home) / "config.json").read_text()
        self.assertNotIn("password", text)
        self.assertEqual(store.load_config()["install_id"], cfg["install_id"])

    @unittest.skipUnless(store.can_remember_secret(), "DPAPI is Windows only")
    def test_remember_is_encrypted(self):
        h = password_hash("hunter2")
        store.remember("alice", h)
        raw = (Path(_tmp_home) / "remember.bin").read_bytes()
        self.assertNotIn(h.encode(), raw)
        self.assertNotIn(b"hunter2", raw)
        self.assertEqual(store.recall(), ("alice", h))
        store.forget()
        self.assertIsNone(store.recall())


class GuiSmokeTest(unittest.TestCase):
    def test_gui_against_fake_server(self):
        try:
            import tkinter as tk
            root = tk.Tk()
        except Exception as e:  # no display
            self.skipTest(f"no display: {e}")
        from barchat.gui import App, MainFrame
        server = FakeServer()
        try:
            root.withdraw()
            app = App(root)
            app.start(Settings(host="127.0.0.1", port=server.port, **FAST), "alice", password_hash("alice"),
                      "barchat-test-gui")
            b = session(server, "bob")
            deadline = time.monotonic() + 5
            while time.monotonic() < deadline and not app.session.state.login_done:
                root.update()
                time.sleep(0.02)
            self.assertIsInstance(app.frame, MainFrame)
            app.session.join("main")
            b.wait_for(lambda st: st.login_done)
            b.join("main")
            b.wait_for(lambda st: "main" in st.channels)
            b.say("main", "hi gui")
            b.pm("alice", "pm to gui")
            deadline = time.monotonic() + 5
            while time.monotonic() < deadline and not ("@bob" in app.frame.convs and "#main" in app.frame.convs
                                                       and app.frame.convs["#main"].shown >= 2):
                root.update()
                time.sleep(0.02)
            self.assertIn("#main", app.frame.convs)
            self.assertIn("@bob", app.frame.convs)
            text = app.frame.convs["#main"].text.get("1.0", "end")
            self.assertIn("hi gui", text)
            friends = app.frame.tree.item("friends", "text")
            self.assertIn("1/1 online", friends)
            b.stop()
            app.quit()
        finally:
            server.close()
            import gc
            app = root = None
            gc.collect()  # free Tk variables on the main thread, not in a network thread's GC


if __name__ == "__main__":
    unittest.main(verbosity=2)
