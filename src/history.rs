//! Screenshot history: PNG files plus a JSON index in
//! `~/.local/share/waypin/history/`.

use crate::config;
use crate::frame::Frame;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Entry {
    pub id: String,
    pub file: String,
    pub width: u32,
    pub height: u32,
    /// RFC 3339 local timestamp.
    pub created: String,
    /// "capture" | "pin" | "file"
    pub source: String,
}

fn index_path() -> PathBuf {
    config::history_dir().join("index.json")
}

fn load_index() -> Vec<Entry> {
    let path = index_path();
    match std::fs::read_to_string(&path) {
        Ok(s) => serde_json::from_str(&s).unwrap_or_default(),
        Err(_) => Vec::new(),
    }
}

fn save_index(entries: &[Entry]) -> Result<()> {
    let path = index_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let s = serde_json::to_string_pretty(entries)?;
    config::write_file_atomic(&path, s.as_bytes())
}

/// Newest first.
pub fn list() -> Vec<Entry> {
    let mut v = load_index();
    v.sort_by(|a, b| b.created.cmp(&a.created));
    v
}

pub fn add(frame: &Frame, source: &str, limit: usize) -> Result<Entry> {
    if limit == 0 {
        anyhow::bail!("history is disabled");
    }
    let dir = config::history_dir();
    std::fs::create_dir_all(&dir)?;
    let now = chrono::Local::now();
    let id = format!(
        "{}_{:06}",
        now.format("%Y%m%d_%H%M%S"),
        now.timestamp_subsec_micros()
    );
    let file = format!("{id}.png");
    let bytes = frame.to_png()?;
    config::write_file_atomic(&dir.join(&file), &bytes)?;
    let entry = Entry {
        id,
        file,
        width: frame.width,
        height: frame.height,
        created: now.to_rfc3339(),
        source: source.to_string(),
    };
    let mut entries = load_index();
    entries.push(entry.clone());
    // Enforce the limit by deleting the oldest entries.
    while entries.len() > limit {
        let old = entries.remove(0);
        let _ = std::fs::remove_file(dir.join(&old.file));
    }
    save_index(&entries)?;
    Ok(entry)
}

pub fn path_of(entry: &Entry) -> PathBuf {
    config::history_dir().join(&entry.file)
}

pub fn load(entry: &Entry) -> Result<Frame> {
    Frame::from_file(&path_of(entry))
}

pub fn remove(id: &str) -> Result<()> {
    let mut entries = load_index();
    if let Some(pos) = entries.iter().position(|e| e.id == id) {
        let e = entries.remove(pos);
        let _ = std::fs::remove_file(config::history_dir().join(&e.file));
        save_index(&entries)?;
    }
    Ok(())
}

pub fn clear() -> Result<()> {
    let dir = config::history_dir();
    for e in load_index() {
        let _ = std::fs::remove_file(dir.join(&e.file));
    }
    save_index(&[])
}

/// Prune entries that no longer have their file on disk.
pub fn prune_missing() -> Result<()> {
    let dir = config::history_dir();
    let mut entries = load_index();
    let before = entries.len();
    entries.retain(|e| dir.join(&e.file).exists());
    if entries.len() != before {
        save_index(&entries)?;
    }
    Ok(())
}

#[allow(dead_code)]
fn _unused(_: fn() -> Result<()>) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_roundtrip_shape() {
        let e = Entry {
            id: "x".into(),
            file: "x.png".into(),
            width: 10,
            height: 20,
            created: "2026-01-01T00:00:00+08:00".into(),
            source: "capture".into(),
        };
        let s = serde_json::to_string(&e).unwrap();
        let d: Entry = serde_json::from_str(&s).unwrap();
        assert_eq!(d.id, "x");
        assert_eq!(d.width, 10);
    }
}
