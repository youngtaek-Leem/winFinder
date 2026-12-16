use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
pub(crate) enum Kind {
    Directory,
    File,
}

pub(crate) struct AccessLog {
    directory: PathBuf,
    recorded: Mutex<HashSet<(Kind, String, i32)>>,
}

impl AccessLog {
    pub(crate) fn new(directory: PathBuf) -> Self {
        Self {
            directory,
            recorded: Mutex::new(HashSet::new()),
        }
    }

    pub(crate) fn record(&self, kind: Kind, path: &Path, error: &io::Error) -> io::Result<()> {
        let Some(code) = error.raw_os_error() else {
            return Ok(());
        };
        let reason = if error.kind() == io::ErrorKind::PermissionDenied {
            "permission_denied"
        } else if cfg!(windows) && matches!(code, 32 | 33) {
            "sharing_violation"
        } else {
            return Ok(());
        };
        let key = (kind, crate::path_key(path), code);
        let mut recorded = self.recorded.lock().unwrap();
        if recorded.contains(&key) {
            return Ok(());
        }
        let mut line = serde_json::to_vec(&serde_json::json!({
            "timestamp": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            "kind": match kind {
                Kind::Directory => "folder",
                Kind::File => "file",
            },
            "path": crate::display_path(path).to_string_lossy(),
            "reason": reason,
            "os_error": code,
            "message": error.to_string(),
        }))?;
        line.push(b'\n');
        fs::create_dir_all(&self.directory)?;
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.directory.join("access-denied.jsonl"))?
            .write_all(&line)?;
        recorded.insert(key);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_os_denials_and_preserves_previous_runs() {
        let dir = tempfile::tempdir().unwrap();
        let index = dir.path().join("index");
        let log = AccessLog::new(index.clone());
        let blocked = dir.path().join("접근 거부");
        let file = blocked.join("문서.txt");
        let denied = io::Error::from_raw_os_error(if cfg!(windows) { 5 } else { 13 });
        let missing = io::Error::from(io::ErrorKind::NotFound);
        log.record(Kind::File, &file, &missing).unwrap();
        assert!(!index.exists());
        log.record(Kind::Directory, &blocked, &denied).unwrap();
        log.record(Kind::Directory, &blocked, &denied).unwrap();
        AccessLog::new(index.clone())
            .record(Kind::File, &file, &denied)
            .unwrap();

        let rows: Vec<serde_json::Value> = fs::read_to_string(index.join("access-denied.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["kind"], "folder");
        assert_eq!(rows[0]["path"], blocked.to_str().unwrap());
        assert_eq!(rows[1]["kind"], "file");
        assert_eq!(rows[1]["path"], file.to_str().unwrap());
        assert_eq!(rows[1]["reason"], "permission_denied");
        assert_eq!(rows[1]["os_error"], denied.raw_os_error().unwrap());
        assert!(
            chrono::DateTime::parse_from_rfc3339(rows[1]["timestamp"].as_str().unwrap()).is_ok()
        );
    }
}
