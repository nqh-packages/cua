// SPDX-License-Identifier: MIT

//! Append-only JSON-lines logs that stay on this machine and only this user
//! can read.

use std::io::Write;
use std::path::Path;

use serde_json::Value;

/// A log is moved aside at this size, so it never holds more than twice it.
const MAX_BYTES: u64 = 4 * 1024 * 1024;

/// Where a log called `name` lives.
pub fn path(name: &str) -> Option<std::path::PathBuf> {
    let home = std::path::PathBuf::from(std::env::var_os("HOME")?);
    Some(home.join(".cua-driver").join(name))
}

pub fn unix_seconds() -> u64 {
    std::time::SystemTime::UNIX_EPOCH
        .elapsed()
        .map_or(0, |elapsed| elapsed.as_secs())
}

pub fn append(path: &Path, line: &Value) {
    if let Err(error) = try_append(path, line) {
        tracing::warn!("could not write {}: {error}", path.display());
    }
}

fn try_append(path: &Path, line: &Value) -> std::io::Result<()> {
    if std::fs::metadata(path).is_ok_and(|file| file.len() >= MAX_BYTES) {
        std::fs::rename(path, path.with_extension("old.jsonl"))?;
    }
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
        .open(path)?
        .write_all(format!("{line}\n").as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_full_log_is_moved_aside() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("new/calls.jsonl");
        append(&path, &json!({ "n": 1 }));
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_len(MAX_BYTES).unwrap();
        append(&path, &json!({ "n": 2 }));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\"n\":2}\n");
        assert!(folder.path().join("new/calls.old.jsonl").exists());
    }
}
