use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use verity_core::json::escape_json_string;

pub use verity_core::handoff::{build_spec_handoff, extract_spec_only};

#[derive(Debug, Clone)]
pub struct RunLog {
    path: PathBuf,
}

impl RunLog {
    pub fn open(repo_dir: &Path) -> Result<Self, std::io::Error> {
        Ok(Self {
            path: repo_dir.join(".verity").join("run-log.jsonl"),
        })
    }

    pub fn append_event(
        &self,
        task_id: &str,
        kind: &str,
        detail: &str,
    ) -> Result<(), std::io::Error> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        let line = format!(
            "{{\"task_id\":{},\"kind\":{},\"detail\":{}}}\n",
            escape_json_string(task_id),
            escape_json_string(kind),
            escape_json_string(detail)
        );
        file.write_all(line.as_bytes())?;
        file.sync_all()
    }

    pub fn read_lines(&self) -> Result<Vec<String>, std::io::Error> {
        if !self.path.exists() {
            return Ok(Vec::new());
        }
        let raw = fs::read_to_string(&self.path)?;
        Ok(raw.lines().map(|l| l.to_string()).collect())
    }
}
