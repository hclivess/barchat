"""tkinter GUI: login screen, then an ICQ-style window (contacts tree on the left, conversation tabs
on the right). The network runs in the Session's thread; this thread only pumps its queue."""
from __future__ import annotations

import time
import tkinter as tk
from tkinter import messagebox, simpledialog, ttk

from . import CLIENT_NAME, store
from .client import DEFAULT_HOST, DEFAULT_PORT, Session, Settings
from .protocol import clean_text, password_hash
from .state import Line

POLL_MS = 100
PRESENCE_ICON = {"offline": "○", "online": "●", "away": "◐",
                 "in battle room": "◆", "in game": "▶"}
PRESENCE_COLOR = {"offline": "#888888", "online": "#1a8f1a", "away": "#c08a00",
                  "in battle room": "#2a6fc0", "in game": "#b02a2a"}


class LoginFrame(ttk.Frame):
    def __init__(self, master, on_login):
        super().__init__(master, padding=16)
        self.on_login = on_login
        self.cfg = store.load_config()
        remembered = store.recall()
        self.remembered_hash = remembered[1] if remembered else None

        ttk.Label(self, text="Beyond All Reason lobby chat", font=("TkDefaultFont", 12, "bold")).grid(
            row=0, column=0, columnspan=2, pady=(0, 10))
        self.user = tk.StringVar(value=(remembered[0] if remembered else self.cfg.get("username", "")))
        self.pw = tk.StringVar()
        self.remember = tk.BooleanVar(value=bool(remembered))
        self.host = tk.StringVar(value=self.cfg.get("host", DEFAULT_HOST))
        self.port = tk.StringVar(value=str(self.cfg.get("port", DEFAULT_PORT)))
        self.tls = tk.StringVar(value=self.cfg.get("tls", "none"))

        rows = [("Username", ttk.Entry(self, textvariable=self.user, width=30)),
                ("Password", ttk.Entry(self, textvariable=self.pw, show="•", width=30)),
                ("Server", ttk.Entry(self, textvariable=self.host, width=30)),
                ("Port", ttk.Entry(self, textvariable=self.port, width=8)),
                ("Encryption", ttk.Combobox(self, textvariable=self.tls, values=["none", "stls", "tls"],
                                            state="readonly", width=8))]
        for i, (label, widget) in enumerate(rows, start=1):
            ttk.Label(self, text=label).grid(row=i, column=0, sticky="e", padx=4, pady=2)
            widget.grid(row=i, column=1, sticky="w", pady=2)
        self.pw_entry = rows[1][1]
        if self.remembered_hash:
            ttk.Label(self, text="(password remembered; type one to replace it)", foreground="#666").grid(
                row=7, column=1, sticky="w")
        rem = ttk.Checkbutton(self, text="Remember me" + ("" if store.can_remember_secret()
                                                         else " (username only on this system)"),
                              variable=self.remember)
        rem.grid(row=8, column=1, sticky="w", pady=4)
        btns = ttk.Frame(self)
        btns.grid(row=9, column=0, columnspan=2, pady=8)
        ttk.Button(btns, text="Log in", command=self.submit).pack(side="left", padx=4)
        ttk.Button(btns, text="Forget saved login", command=self.forget).pack(side="left", padx=4)
        self.msg = ttk.Label(self, text="", foreground="#b02a2a", wraplength=360)
        self.msg.grid(row=10, column=0, columnspan=2)
        ttk.Label(self, foreground="#666", wraplength=360, text=(
            "Note: the BAR server (server4) only offers the unencrypted port today, like the official "
            "client. Logging in here signs out your other session of the same account.")).grid(
            row=11, column=0, columnspan=2, pady=(8, 0))
        (self.pw_entry if self.user.get() else rows[0][1]).focus_set()
        master.bind("<Return>", lambda e: self.submit())

    def forget(self):
        store.forget()
        self.remembered_hash = None
        self.remember.set(False)
        self.msg.config(text="Saved login removed.")

    def submit(self):
        user = self.user.get().strip()
        if not user or " " in user:
            self.msg.config(text="Enter your BAR username.")
            return
        pw = self.pw.get()
        if pw:
            pw_hash = password_hash(pw)
        elif self.remembered_hash:
            pw_hash = self.remembered_hash
        else:
            self.msg.config(text="Enter your password.")
            return
        self.pw.set("")  # do not keep the plain password around
        try:
            port = int(self.port.get())
        except ValueError:
            self.msg.config(text="Port must be a number.")
            return
        self.cfg.update(username=user if self.remember.get() else "", host=self.host.get().strip(),
                        port=port, tls=self.tls.get())
        store.save_config(self.cfg)
        if self.remember.get():
            store.remember(user, pw_hash)
        else:
            store.forget()
        settings = Settings(host=self.cfg["host"], port=port, tls=self.tls.get())
        self.on_login(settings, user, pw_hash, self.cfg["install_id"])


class Conversation(ttk.Frame):
    def __init__(self, master, key: str, on_send, members: bool):
        super().__init__(master)
        self.key = key
        body = ttk.Frame(self)
        body.pack(fill="both", expand=True)
        self.text = tk.Text(body, wrap="word", state="disabled", height=20, width=60)
        sb = ttk.Scrollbar(body, command=self.text.yview)
        self.text.configure(yscrollcommand=sb.set)
        self.text.tag_configure("sys", foreground="#777777")
        self.text.tag_configure("who", foreground="#2a4fa0")
        self.text.tag_configure("ts", foreground="#999999")
        self.text.pack(side="left", fill="both", expand=True)
        sb.pack(side="left", fill="y")
        self.members = None
        if members:
            self.members = tk.Listbox(body, width=18)
            self.members.pack(side="left", fill="y")
        self.entry = ttk.Entry(self)
        self.entry.pack(fill="x")
        self.entry.bind("<Return>", lambda e: self._send(on_send))
        self.shown = 0

    def _send(self, on_send):
        text = self.entry.get().strip()
        if text:
            on_send(self.key, text)
            self.entry.delete(0, "end")
        return "break"

    def show(self, lines: list[Line]):
        if self.shown > len(lines):  # history was trimmed at the front: redraw
            self.shown = 0
            self.text.configure(state="normal")
            self.text.delete("1.0", "end")
            self.text.configure(state="disabled")
        new = lines[self.shown:]
        if not new:
            return
        self.text.configure(state="normal")
        for ln in new:
            self.text.insert("end", time.strftime("%H:%M ", time.localtime(ln.ts)), "ts")
            if ln.kind == "sys":
                self.text.insert("end", ln.text + "\n", "sys")
            elif ln.kind == "ex":
                self.text.insert("end", f"* {ln.who} {ln.text}\n", "who")
            else:
                self.text.insert("end", f"<{ln.who}> ", "who")
                self.text.insert("end", ln.text + "\n")
        self.text.configure(state="disabled")
        self.text.see("end")
        self.shown = len(lines)


class MainFrame(ttk.Frame):
    def __init__(self, master, session: Session, on_logout):
        super().__init__(master)
        self.session, self.st, self.on_logout = session, session.state, on_logout
        top = ttk.Frame(self)
        top.pack(fill="x")
        for text, cmd in [("Join channel", self.join_dialog), ("Message user", self.pm_dialog),
                          ("Add friend", self.add_friend), ("Close tab", self.close_tab),
                          ("Log out", self.logout)]:
            ttk.Button(top, text=text, command=cmd).pack(side="left", padx=2, pady=2)
        self.status = ttk.Label(top, text="")
        self.status.pack(side="right", padx=6)

        pane = ttk.PanedWindow(self, orient="horizontal")
        pane.pack(fill="both", expand=True)
        left = ttk.Frame(pane)
        self.tree = ttk.Treeview(left, show="tree", selectmode="browse")
        self.tree.pack(fill="both", expand=True)
        for k, label in [("friends", "Friends"), ("requests", "Friend requests"),
                         ("channels", "Channels"), ("pms", "Private chats")]:
            self.tree.insert("", "end", iid=k, text=label, open=True)
        for p, c in PRESENCE_COLOR.items():
            self.tree.tag_configure(p, foreground=c)
        self.tree.tag_configure("unread", font=("TkDefaultFont", 9, "bold"))
        self.tree.bind("<Double-1>", self.on_open)
        self.tree.bind("<Button-3>", self.on_menu)
        pane.add(left, weight=1)
        self.tabs = ttk.Notebook(pane)
        self.tabs.bind("<<NotebookTabChanged>>", self.on_tab)
        pane.add(self.tabs, weight=4)
        self.convs: dict[str, Conversation] = {}
        self.open_conv("server")

    # ---------------------------------------------------------- conversations
    def lines_for(self, key: str) -> list[Line]:
        if key == "server":
            return self.st.server
        if key.startswith("#"):
            ch = self.st.channels.get(key[1:])
            return ch.lines if ch else []
        return self.st.pm_lines(key[1:])

    def open_conv(self, key: str, select: bool = True) -> Conversation:
        conv = self.convs.get(key)
        if conv is None:
            conv = Conversation(self.tabs, key, self.send, members=key.startswith("#"))
            self.convs[key] = conv
            self.tabs.add(conv, text=key)
        if select:
            self.tabs.select(conv)
            self.st.set_active(key)
        conv.show(self.lines_for(key))
        return conv

    def send(self, key: str, text: str):
        try:
            if key.startswith("#"):
                self.session.say(key[1:], text)
            elif key.startswith("@"):
                self.session.pm(key[1:], text)
            else:
                self.session.send(clean_text(text))  # the server tab sends raw protocol commands
        except ValueError as e:
            messagebox.showerror("barchat", str(e))

    def on_tab(self, _e=None):
        try:
            conv = self.nametowidget(self.tabs.select())
        except (KeyError, tk.TclError):
            return
        self.st.set_active(conv.key)
        self.refresh_titles()
        self.refresh_tree()

    def close_tab(self):
        sel = self.tabs.select()
        if not sel:
            return
        conv = self.nametowidget(sel)
        if conv.key == "server":
            return
        if conv.key.startswith("#"):
            self.session.leave(conv.key[1:])
        self.tabs.forget(conv)
        del self.convs[conv.key]
        conv.destroy()

    # ---------------------------------------------------------- dialogs
    def join_dialog(self):
        self.session.send("CHANNELS")
        win = tk.Toplevel(self)
        win.title("Join channel")
        lb = tk.Listbox(win, width=40, height=15)
        lb.pack(fill="both", expand=True, padx=6, pady=6)
        name = tk.StringVar()
        ttk.Entry(win, textvariable=name).pack(fill="x", padx=6)

        def fill():
            if not lb.winfo_exists():
                return
            lb.delete(0, "end")
            for n, c in sorted(self.st.channel_list.items(), key=lambda x: (-x[1], x[0])):
                lb.insert("end", f"{n}  ({c})")
            win.after(1000, fill)

        def go(_e=None):
            sel = lb.curselection()
            n = name.get().strip().lstrip("#") or (lb.get(sel[0]).split()[0] if sel else "")
            if n:
                try:
                    self.session.join(n)
                except ValueError as e:
                    messagebox.showerror("barchat", str(e))
                    return
                win.destroy()

        lb.bind("<Double-1>", go)
        ttk.Button(win, text="Join", command=go).pack(pady=6)
        fill()

    def pm_dialog(self):
        n = simpledialog.askstring("Message user", "Username:", parent=self)
        if n and n.strip():
            self.open_conv("@" + n.strip())

    def add_friend(self):
        n = simpledialog.askstring("Add friend", "Send a friend request to:", parent=self)
        if n and n.strip():
            self.session.friend("FRIENDREQUEST", n.strip())
            self.st.sys(f"friend request sent to {n.strip()}")
            self.refresh("server")

    def logout(self):
        self.session.stop()
        self.on_logout()

    # ---------------------------------------------------------- tree
    def on_open(self, _e):
        iid = self.tree.focus()
        parent = self.tree.parent(iid)
        if not parent:
            return
        name = self.tree.item(iid, "values")[0]
        if parent in ("friends", "pms"):
            self.open_conv("@" + name)
        elif parent == "channels":
            self.open_conv("#" + name)
        elif parent == "requests":
            self.on_menu(_e)

    def on_menu(self, e):
        iid = self.tree.identify_row(e.y) or self.tree.focus()
        if not iid or not self.tree.parent(iid):
            return
        parent, name = self.tree.parent(iid), self.tree.item(iid, "values")[0]
        m = tk.Menu(self, tearoff=0)
        if parent == "requests":
            m.add_command(label=f"Accept {name}", command=lambda: self.session.friend("ACCEPTFRIENDREQUEST", name))
            m.add_command(label=f"Decline {name}", command=lambda: self.session.friend("DECLINEFRIENDREQUEST", name))
        elif parent == "friends":
            m.add_command(label="Message", command=lambda: self.open_conv("@" + name))
            m.add_command(label=f"Unfriend {name}", command=lambda: self.session.friend("UNFRIEND", name))
        elif parent == "channels":
            m.add_command(label="Open", command=lambda: self.open_conv("#" + name))
        elif parent == "pms":
            m.add_command(label="Open", command=lambda: self.open_conv("@" + name))
            m.add_command(label="Add friend", command=lambda: self.session.friend("FRIENDREQUEST", name))
        m.tk_popup(e.x_root, e.y_root)

    def _set_children(self, parent: str, rows: list[tuple[str, str, tuple]]):
        want = [f"{parent}:{name}" for name, _, _ in rows]
        for iid in self.tree.get_children(parent):
            if iid not in want:
                self.tree.delete(iid)
        for i, (name, text, tags) in enumerate(rows):
            iid = f"{parent}:{name}"
            if self.tree.exists(iid):
                self.tree.item(iid, text=text, tags=tags, values=(name,))
                self.tree.move(iid, parent, i)
            else:
                self.tree.insert(parent, i, iid=iid, text=text, tags=tags, values=(name,))

    def refresh_tree(self):
        st = self.st
        order = ["in game", "in battle room", "online", "away", "offline"]
        friends = sorted(st.friends, key=lambda n: (order.index(st.presence(n)), n.lower()))
        rows = []
        for n in friends:
            p = st.presence(n)
            u = st.unread.get("@" + n, 0)
            rows.append((n, f"{PRESENCE_ICON[p]} {n} - {p}" + (f"  ({u})" if u else ""),
                         (p,) + (("unread",) if u else ())))
        self._set_children("friends", rows)
        online = sum(1 for n in st.friends if n in st.users)
        self.tree.item("friends", text=f"Friends ({online}/{len(st.friends)} online)")
        self._set_children("requests", [(n, f"? {n} wants to be your friend", ("away",))
                                        for n in sorted(st.requests)])
        self.tree.item("requests", text=f"Friend requests ({len(st.requests)})")
        rows = []
        for n in sorted(st.channels):
            u = st.unread.get("#" + n, 0)
            rows.append((n, f"#{n}" + (f"  ({u})" if u else ""), ("unread",) if u else ()))
        self._set_children("channels", rows)
        rows = []
        for n in sorted(st.pms):
            u = st.unread.get("@" + n, 0)
            p = st.presence(n)
            rows.append((n, f"{PRESENCE_ICON[p]} {n}" + (f"  ({u})" if u else ""),
                         (p,) + (("unread",) if u else ())))
        self._set_children("pms", rows)

    def refresh_titles(self):
        for key, conv in self.convs.items():
            u = self.st.unread.get(key, 0)
            self.tabs.tab(conv, text=key + (f" ({u})" if u else ""))

    def refresh(self, *keys):
        for key in keys or self.convs:
            conv = self.convs.get(key)
            if conv:
                conv.show(self.lines_for(key))

    # ---------------------------------------------------------- the poll
    def tick(self, changed: set[str]):
        st = self.st
        self.status.config(text=self.session.status)
        for c in changed:
            kind, _, name = c.partition(":")
            if kind == "chan":
                if name in st.channels and "#" + name not in self.convs:
                    self.open_conv("#" + name, select=False)
                self.refresh("#" + name)
            elif kind == "pm":
                if "@" + name not in self.convs:
                    self.open_conv("@" + name, select=False)
                self.refresh("@" + name)
            elif kind == "members":
                conv, ch = self.convs.get("#" + name), st.channels.get(name)
                if conv and conv.members is not None and ch:
                    conv.members.delete(0, "end")
                    for n in sorted(ch.members, key=str.lower):
                        conv.members.insert("end", n)
            elif kind == "server":
                self.refresh("server")
        if changed:
            self.refresh_titles()
            self.refresh_tree()
            total = sum(st.unread.values())
            self.winfo_toplevel().title(f"{CLIENT_NAME}" + (f" ({total})" if total else "")
                                        + (f" - {st.me}" if st.me else ""))


class App:
    def __init__(self, root: tk.Tk):
        self.root = root
        root.title(CLIENT_NAME)
        root.geometry("900x600")
        self.session: Session | None = None
        self.frame: ttk.Frame | None = None
        self.show_login()
        root.protocol("WM_DELETE_WINDOW", self.quit)
        root.after(POLL_MS, self.poll)

    def _swap(self, frame):
        if self.frame is not None:
            self.frame.destroy()
        self.frame = frame
        frame.pack(fill="both", expand=True)

    def show_login(self, message: str = ""):
        self.session = None
        f = LoginFrame(self.root, self.start)
        self._swap(f)
        if message:
            f.msg.config(text=message)

    def start(self, settings, user, pw_hash, install_id):
        self.root.unbind("<Return>")
        self.session = Session(settings, user, pw_hash, install_id)
        self._swap(MainFrame(self.root, self.session, self.show_login))
        self.session.start()

    def poll(self):
        s = self.session
        if s is not None and isinstance(self.frame, MainFrame):
            changed = s.pump()
            if s.state.denied and not s.state.logged_in and not s.conn.is_alive():
                self.show_login(f"Login failed: {s.state.denied}")
            elif changed:
                self.frame.tick(changed)
        self.root.after(POLL_MS, self.poll)

    def quit(self):
        if self.session:
            self.session.stop()
        self.root.destroy()


def main(argv=None):
    root = tk.Tk()
    App(root)
    root.mainloop()
