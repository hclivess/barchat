//! Chat history on disk: one file per conversation, one JSON object per line, appended as messages
//! arrive. Lives in `<store dir>/history/<account>/`: `chan_<name>.jsonl` for a channel,
//! `pm_<user>.jsonl` for a private chat. Opening a conversation reads back the last `MAX_LINES`.
//!
//! Only what people said is kept (messages and /me actions), never system lines. The files are
//! plain text and stay on this computer; delete the folder to forget them.

use crate::state::{Kind, Line, MAX_LINES};
use serde_json::{json, Value};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// The file of a conversation key ("#main", "@bob"); None for the server tab.
pub fn file(dir: &Path, key: &str) -> Option<PathBuf> {
    let (prefix, name) = if let Some(n) = key.strip_prefix('#') {
        ("chan_", n)
    } else {
        ("pm_", key.strip_prefix('@')?)
    };
    let safe: String = name.chars().map(|c| if c.is_alphanumeric() || "_-[].".contains(c) { c } else { '_' }).collect();
    (!safe.is_empty()).then(|| dir.join(format!("{prefix}{safe}.jsonl")))
}

pub fn append(dir: &Path, key: &str, line: &Line) -> io::Result<()> {
    let Some(path) = file(dir, key) else { return Ok(()) };
    let kind = match line.kind {
        Kind::Say => "say",
        Kind::Ex => "ex",
        Kind::Sys => return Ok(()),
    };
    fs::create_dir_all(dir)?;
    let mut f = OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(f, "{}", json!({"ts": line.ts, "who": line.who, "text": line.text, "kind": kind}))
}

/// The last `MAX_LINES` lines of a conversation, oldest first. Reads only the file's tail, so a
/// history of years costs the same to open as one of a day.
pub fn load(dir: &Path, key: &str) -> Vec<Line> {
    let Some(path) = file(dir, key) else { return Vec::new() };
    let Ok(mut f) = File::open(path) else { return Vec::new() };
    // a chat line is rarely over 512 bytes as JSON: this tail holds MAX_LINES of them
    let tail = (MAX_LINES as u64) * 512;
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(tail);
    if f.seek(SeekFrom::Start(start)).is_err() {
        return Vec::new();
    }
    let mut buf = Vec::new();
    if f.read_to_end(&mut buf).is_err() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&buf);
    let mut it = text.lines();
    if start > 0 {
        it.next(); // the first line may be cut
    }
    let mut out: Vec<Line> = it
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter_map(|v| {
            let kind = match v.get("kind")?.as_str()? {
                "say" => Kind::Say,
                "ex" => Kind::Ex,
                _ => return None,
            };
            Some(Line { ts: v.get("ts")?.as_u64()?, who: v.get("who")?.as_str()?.to_string(), text: v.get("text")?.as_str()?.to_string(), kind })
        })
        .collect();
    if out.len() > MAX_LINES {
        out.drain(..out.len() - MAX_LINES);
    }
    out
}
