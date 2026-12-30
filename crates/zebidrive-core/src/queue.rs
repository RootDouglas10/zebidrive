use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::params;

use crate::db::StateDb;
use crate::Result;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueOp {
    Upload,
    Download,
    Trash,
}

impl QueueOp {
    pub fn as_str(&self) -> &'static str {
        match self {
            QueueOp::Upload => "UPLOAD",
            QueueOp::Download => "DOWNLOAD",
            QueueOp::Trash => "TRASH",
        }
    }

    pub fn from_db(value: &str) -> Self {
        match value {
            "DOWNLOAD" => QueueOp::Download,
            "TRASH" => QueueOp::Trash,
            _ => QueueOp::Upload,
        }
    }
}

#[derive(Debug, Clone)]
pub struct QueuedTask {
    pub id: i64,
    pub remote_id: Option<String>,
    pub local_rel_path: String,
    pub operation: QueueOp,
    pub retry_count: i64,
}

pub fn now_epoch_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn default_sync_root_dir() -> Result<PathBuf> {
    let home = dirs::home_dir().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "No se pudo determinar el directorio home del usuario",
        )
    })?;
    Ok(home.join("ZebiDrive"))
}

pub fn should_ignore_rel_path(rel_path: &str) -> bool {
    let normalized = rel_path.replace('\\', "/");
    if normalized.is_empty() {
        return true;
    }

    for seg in normalized.split('/') {
        if seg.starts_with(".~lock.")
            || seg.ends_with(".zebidrive.part")
            || seg.ends_with(".swp")
            || seg.ends_with(".tmp")
            || seg.contains(".conflict-")
            || seg == ".git"
        {
            return true;
        }
    }
    false
}

pub fn build_conflict_path(target_path: &Path) -> PathBuf {
    let ts = now_epoch_secs();
    let parent = target_path.parent().unwrap_or_else(|| Path::new("."));
    let stem = target_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("archivo");
    let ext = target_path.extension().and_then(|e| e.to_str());

    match ext {
        Some(e) if !e.is_empty() => parent.join(format!("{stem}.conflict-{ts}.{e}")),
        _ => parent.join(format!("{stem}.conflict-{ts}")),
    }
}

impl StateDb {
    pub fn enqueue_task(
        &self,
        remote_id: Option<&str>,
        local_rel_path: &str,
        op: QueueOp,
    ) -> Result<()> {
        let now = now_epoch_secs();
        let exists: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM transfer_queue
             WHERE local_rel_path = ?1 AND operation = ?2",
            params![local_rel_path, op.as_str()],
            |row| row.get(0),
        )?;

        if exists > 0 {
            self.conn.execute(
                "UPDATE transfer_queue
                 SET remote_id = COALESCE(?1, remote_id), updated_at = ?2
                 WHERE local_rel_path = ?3 AND operation = ?4",
                params![remote_id, now, local_rel_path, op.as_str()],
            )?;
            return Ok(());
        }

        self.conn.execute(
            "INSERT INTO transfer_queue (
                remote_id, local_rel_path, operation, retry_count, updated_at
            ) VALUES (?1, ?2, ?3, 0, ?4)",
            params![remote_id, local_rel_path, op.as_str(), now],
        )?;
        Ok(())
    }

    pub fn next_ready_tasks(&self, limit: usize) -> Result<Vec<QueuedTask>> {
        let now = now_epoch_secs();
        let mut stmt = self.conn.prepare(
            "SELECT id, remote_id, local_rel_path, operation, retry_count
             FROM transfer_queue
             WHERE retry_count < 6
               AND (?1 - updated_at) >= CASE
                   WHEN retry_count = 0 THEN 0
                   WHEN retry_count = 1 THEN 5
                   WHEN retry_count = 2 THEN 15
                   WHEN retry_count = 3 THEN 45
                   WHEN retry_count = 4 THEN 120
                   ELSE 300
               END
             ORDER BY id ASC
             LIMIT ?2",
        )?;

        let rows = stmt.query_map(params![now, limit as i64], |row| {
            let op_str: String = row.get(3)?;
            Ok(QueuedTask {
                id: row.get(0)?,
                remote_id: row.get(1)?,
                local_rel_path: row.get(2)?,
                operation: QueueOp::from_db(&op_str),
                retry_count: row.get(4)?,
            })
        })?;

        let mut tasks = Vec::new();
        for r in rows {
            tasks.push(r?);
        }
        Ok(tasks)
    }

    pub fn complete_task(&self, task_id: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM transfer_queue WHERE id = ?1", params![task_id])?;
        Ok(())
    }

    pub fn fail_task(&self, task_id: i64, error_msg: &str) -> Result<()> {
        let now = now_epoch_secs();
        self.conn.execute(
            "UPDATE transfer_queue
             SET retry_count = retry_count + 1,
                 last_error = ?1,
                 updated_at = ?2
             WHERE id = ?3",
            params![error_msg, now, task_id],
        )?;
        Ok(())
    }

    pub fn find_remote_id_by_rel_path(&self, rel_path: &str) -> Result<Option<String>> {
        let mut stmt = self.conn.prepare(
            "SELECT remote_id FROM tracked_items
             WHERE local_rel_path = ?1 AND is_folder = 0
             LIMIT 1",
        )?;
        let mut rows = stmt.query(params![rel_path])?;
        if let Some(row) = rows.next()? {
            return Ok(Some(row.get(0)?));
        }
        Ok(None)
    }

    pub fn get_local_md5(&self, remote_id: &str) -> Result<Option<String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT local_md5 FROM tracked_items WHERE remote_id = ?1")?;
        let mut rows = stmt.query(params![remote_id])?;
        if let Some(row) = rows.next()? {
            return Ok(row.get(0)?);
        }
        Ok(None)
    }

    pub fn pending_queue_count(&self) -> Result<i64> {
        let count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM transfer_queue", [], |row| row.get(0))?;
        Ok(count)
    }
}