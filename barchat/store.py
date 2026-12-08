"""Local settings: the per-install id and the optional "remember me".

Where: %APPDATA%\\barchat\\ on Windows, ~/.config/barchat/ elsewhere (BARCHAT_HOME overrides).
- config.json   : last username, server settings, the random install id. No secrets.
- remember.bin  : only with "remember me", only on Windows. The protocol's password hash
                  (base64 md5, which is what LOGIN sends) encrypted with Windows DPAPI
                  (CryptProtectData, bound to your Windows user account). The plain password is
                  never written anywhere. Untick "remember me" or press "Forget" to delete it.
On other systems "remember me" keeps only the username.
"""
from __future__ import annotations

import json
import os
import sys
import uuid
from pathlib import Path


def home() -> Path:
    if os.environ.get("BARCHAT_HOME"):
        p = Path(os.environ["BARCHAT_HOME"])
    elif sys.platform == "win32":
        p = Path(os.environ.get("APPDATA", Path.home())) / "barchat"
    else:
        p = Path.home() / ".config" / "barchat"
    p.mkdir(parents=True, exist_ok=True)
    return p


def load_config() -> dict:
    f = home() / "config.json"
    try:
        cfg = json.loads(f.read_text("utf-8"))
    except (OSError, ValueError):
        cfg = {}
    if not cfg.get("install_id"):
        cfg["install_id"] = "barchat-" + uuid.uuid4().hex
        save_config(cfg)
    return cfg


def save_config(cfg: dict) -> None:
    safe = {k: v for k, v in cfg.items() if k not in ("password", "pw_hash")}
    (home() / "config.json").write_text(json.dumps(safe, indent=2), "utf-8")


# ------------------------------------------------------------ DPAPI (Windows only)

def can_remember_secret() -> bool:
    return sys.platform == "win32"


def _dpapi(data: bytes, protect: bool) -> bytes:
    import ctypes
    from ctypes import wintypes

    class BLOB(ctypes.Structure):
        _fields_ = [("cbData", wintypes.DWORD), ("pbData", ctypes.POINTER(ctypes.c_char))]

    crypt32, kernel32 = ctypes.windll.crypt32, ctypes.windll.kernel32
    buf = ctypes.create_string_buffer(data, len(data))
    src = BLOB(len(data), ctypes.cast(buf, ctypes.POINTER(ctypes.c_char)))
    dst = BLOB()
    entropy_raw = b"barchat-remember-v1"
    ebuf = ctypes.create_string_buffer(entropy_raw, len(entropy_raw))
    entropy = BLOB(len(entropy_raw), ctypes.cast(ebuf, ctypes.POINTER(ctypes.c_char)))
    fn = crypt32.CryptProtectData if protect else crypt32.CryptUnprotectData
    CRYPTPROTECT_UI_FORBIDDEN = 0x1
    if protect:
        ok = fn(ctypes.byref(src), "barchat", ctypes.byref(entropy), None, None,
                CRYPTPROTECT_UI_FORBIDDEN, ctypes.byref(dst))
    else:
        ok = fn(ctypes.byref(src), None, ctypes.byref(entropy), None, None,
                CRYPTPROTECT_UI_FORBIDDEN, ctypes.byref(dst))
    if not ok:
        raise OSError("DPAPI call failed")
    try:
        return ctypes.string_at(dst.pbData, dst.cbData)
    finally:
        kernel32.LocalFree(dst.pbData)


def remember(username: str, pw_hash: str) -> None:
    if not can_remember_secret():
        return
    blob = _dpapi(json.dumps({"u": username, "h": pw_hash}).encode(), protect=True)
    (home() / "remember.bin").write_bytes(blob)


def recall() -> tuple[str, str] | None:
    f = home() / "remember.bin"
    if not can_remember_secret() or not f.exists():
        return None
    try:
        d = json.loads(_dpapi(f.read_bytes(), protect=False))
        return d["u"], d["h"]
    except (OSError, ValueError, KeyError):
        return None


def forget() -> None:
    try:
        (home() / "remember.bin").unlink()
    except FileNotFoundError:
        pass
