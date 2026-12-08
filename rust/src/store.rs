//! Local settings: the per-install id and the optional "remember me". Port of `barchat/store.py`,
//! same files and formats, so the Python and Rust builds share them.
//!
//! Where: `%APPDATA%\barchat\` on Windows, `~/Library/Application Support/barchat/` on macOS,
//! `$XDG_CONFIG_HOME/barchat/` (or `~/.config/barchat/`) on Linux. `BARCHAT_HOME` overrides.
//! - config.json  : last username, server settings, the random install id, sound/notification
//!   options. No secrets.
//! - remember.bin : only with "remember me", only on Windows. The protocol's password hash
//!   (base64 md5, which is what LOGIN sends) encrypted with Windows DPAPI
//!   (CryptProtectData, bound to your Windows user account). The plain password is
//!   never written anywhere. Untick "remember me" or press "Forget" to delete it.
//!
//! On other systems "remember me" keeps only the username.

use serde_json::{Map, Value};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Store {
    dir: PathBuf,
}

/// Keys that must never reach config.json, whoever puts them there.
const SECRET_KEYS: [&str; 2] = ["password", "pw_hash"];

impl Store {
    pub fn at(dir: impl Into<PathBuf>) -> Store {
        Store { dir: dir.into() }
    }

    pub fn default_location() -> Store {
        if let Some(h) = std::env::var_os("BARCHAT_HOME").filter(|h| !h.is_empty()) {
            return Store::at(h);
        }
        let home = || std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from).unwrap_or_default();
        let base = if cfg!(windows) {
            std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(home)
        } else if cfg!(target_os = "macos") {
            home().join("Library").join("Application Support")
        } else {
            std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home().join(".config"))
        };
        Store::at(base.join("barchat"))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn ensure(&self) -> io::Result<()> {
        fs::create_dir_all(&self.dir)
    }

    /// Write `data` under a temporary name next to `name` and rename it into place: a file under the
    /// final name is always complete.
    fn write_atomic(&self, name: &str, data: &[u8]) -> io::Result<()> {
        self.ensure()?;
        let tmp = self.dir.join(format!("{name}.tmp"));
        fs::write(&tmp, data)?;
        fs::rename(&tmp, self.dir.join(name)).inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })
    }

    pub fn load_config(&self) -> Map<String, Value> {
        let mut cfg = fs::read_to_string(self.dir.join("config.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .and_then(|v| v.as_object().cloned())
            .unwrap_or_default();
        if cfg.get("install_id").and_then(Value::as_str).is_none_or(str::is_empty) {
            cfg.insert("install_id".into(), Value::String(format!("barchat-{}", uuid::Uuid::new_v4().simple())));
            let _ = self.save_config(&cfg);
        }
        cfg
    }

    pub fn save_config(&self, cfg: &Map<String, Value>) -> io::Result<()> {
        let safe: Map<String, Value> =
            cfg.iter().filter(|(k, _)| !SECRET_KEYS.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect();
        let text = serde_json::to_string_pretty(&Value::Object(safe)).map_err(io::Error::other)?;
        self.write_atomic("config.json", text.as_bytes())
    }

    pub fn can_remember_secret() -> bool {
        cfg!(windows)
    }

    pub fn remember(&self, username: &str, pw_hash: &str) -> io::Result<()> {
        if !Store::can_remember_secret() {
            return Ok(());
        }
        let plain = serde_json::json!({"u": username, "h": pw_hash}).to_string();
        let blob = dpapi::protect(plain.as_bytes())?;
        self.write_atomic("remember.bin", &blob)
    }

    pub fn recall(&self) -> Option<(String, String)> {
        if !Store::can_remember_secret() {
            return None;
        }
        let raw = fs::read(self.dir.join("remember.bin")).ok()?;
        let plain = dpapi::unprotect(&raw).ok()?;
        let v: Value = serde_json::from_slice(&plain).ok()?;
        Some((v.get("u")?.as_str()?.to_string(), v.get("h")?.as_str()?.to_string()))
    }

    pub fn forget(&self) {
        let _ = fs::remove_file(self.dir.join("remember.bin"));
    }
}

#[cfg(windows)]
mod dpapi {
    //! CryptProtectData / CryptUnprotectData with the same description, entropy and flags as the
    //! Python version, so either build reads the other's remember.bin.
    use std::io;
    use windows_sys::Win32::Foundation::{LocalFree, HLOCAL};
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    const ENTROPY: &[u8] = b"barchat-remember-v1";

    fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
        CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr() as *mut u8 }
    }

    fn call(data: &[u8], protect: bool) -> io::Result<Vec<u8>> {
        let input = blob(data);
        let entropy = blob(ENTROPY);
        let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
        let descr: Vec<u16> = "barchat\0".encode_utf16().collect();
        // SAFETY: every pointer refers to memory alive for the call; the output buffer is
        // allocated by the system and released with LocalFree below.
        let ok = unsafe {
            if protect {
                CryptProtectData(&input, descr.as_ptr(), &entropy, std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
            } else {
                CryptUnprotectData(&input, std::ptr::null_mut(), &entropy, std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
            }
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: on success pbData points to cbData bytes owned by us until LocalFree.
        let v = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec() };
        unsafe { LocalFree(out.pbData as HLOCAL) };
        Ok(v)
    }

    pub fn protect(data: &[u8]) -> io::Result<Vec<u8>> {
        call(data, true)
    }

    pub fn unprotect(data: &[u8]) -> io::Result<Vec<u8>> {
        call(data, false)
    }
}

#[cfg(not(windows))]
mod dpapi {
    use std::io;
    pub fn protect(_data: &[u8]) -> io::Result<Vec<u8>> {
        Err(io::Error::other("DPAPI is Windows only"))
    }
    pub fn unprotect(_data: &[u8]) -> io::Result<Vec<u8>> {
        Err(io::Error::other("DPAPI is Windows only"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store(tag: &str) -> Store {
        let d = std::env::temp_dir().join(format!("barchat-rs-test-{tag}-{}", uuid::Uuid::new_v4().simple()));
        Store::at(d)
    }

    #[test]
    fn config_has_no_secret_and_install_id_is_stable() {
        let s = temp_store("cfg");
        let mut cfg = s.load_config();
        let id = cfg["install_id"].as_str().unwrap().to_string();
        assert!(id.starts_with("barchat-") && id.len() == "barchat-".len() + 32);
        cfg.insert("password".into(), Value::String("x".into()));
        cfg.insert("pw_hash".into(), Value::String("y".into()));
        s.save_config(&cfg).unwrap();
        let text = fs::read_to_string(s.dir().join("config.json")).unwrap();
        assert!(!text.contains("password") && !text.contains("pw_hash"));
        assert_eq!(s.load_config()["install_id"].as_str().unwrap(), id);
        let _ = fs::remove_dir_all(s.dir());
    }

    #[cfg(windows)]
    #[test]
    fn remember_is_encrypted() {
        let s = temp_store("dpapi");
        let h = crate::protocol::password_hash("hunter2");
        s.remember("alice", &h).unwrap();
        let raw = fs::read(s.dir().join("remember.bin")).unwrap();
        assert!(!raw.windows(h.len()).any(|w| w == h.as_bytes()));
        assert!(!raw.windows(7).any(|w| w == b"hunter2"));
        assert_eq!(s.recall(), Some(("alice".to_string(), h)));
        s.forget();
        assert_eq!(s.recall(), None);
        let _ = fs::remove_dir_all(s.dir());
    }
}
