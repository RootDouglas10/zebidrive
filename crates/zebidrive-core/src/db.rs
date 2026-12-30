use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use zebidrive_api::client::DriveFile;

use crate::Result;

#[derive(Debug, Clone, Serialize)]
pub struct TrackedItem {
    pub remote_id: String,
    pub parent_remote_id: Option<String>,
    pub name: String,
    pub local_rel_path: Option<String>,
    pub is_folder: bool,
    pub mime_type: String,
    pub size_bytes: Option<u64>,
    pub remote_md5: Option<String>,
    pub local_md5: Option<String>,
    pub remote_mtime: Option<String>,
    pub sync_state: String,
}

#[derive(Debug, Clone, Default)]
pub struct DbSummary {
    pub total_items: usize,
    pub total_folders: usize,
    pub total_files: usize,
    pub synced_items: usize,
    pub remote_only_items: usize,
    pub start_page_token: Option<String>,
}

pub fn default_state_db_path() -> Result<PathBuf> {
    let base = dirs::data_local_dir().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "No se pudo determinar el directorio de datos locales del usuario",
        )
    })?;
    Ok(base.join("zebidrive").join("state.db"))
}

pub struct StateDb {
    pub(crate) conn: Connection,
    path: PathBuf,
}

impl StateDb {
    pub fn open_default() -> Result<Self> {
        let path = default_state_db_path()?;
        Self::open(&path)
    }

    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;",
        )?;

        let db = Self {
            conn,
            path: path.to_path_buf(),
        };
        db.init_schema()?;
        Ok(db)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn init_schema(&self) -> Result<()> {
        self.conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS sync_metadata (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS tracked_items (
                remote_id TEXT PRIMARY KEY,
                parent_remote_id TEXT,
                name TEXT NOT NULL,
                local_rel_path TEXT,
                local_inode INTEGER,
                is_folder INTEGER NOT NULL DEFAULT 0,
                mime_type TEXT NOT NULL,
                size_bytes INTEGER,
                remote_md5 TEXT,
                local_md5 TEXT,
                remote_mtime TEXT,
                local_mtime INTEGER,
                sync_state TEXT NOT NULL DEFAULT 'REMOTE_ONLY'
            );

            CREATE INDEX IF NOT EXISTS idx_tracked_parent
                ON tracked_items(parent_remote_id);
            CREATE INDEX IF NOT EXISTS idx_tracked_rel_path
                ON tracked_items(local_rel_path);

            CREATE TABLE IF NOT EXISTS transfer_queue (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                remote_id TEXT,
                local_rel_path TEXT NOT NULL,
                operation TEXT NOT NULL,
                resumable_session_uri TEXT,
                retry_count INTEGER NOT NULL DEFAULT 0,
                last_error TEXT,
                updated_at INTEGER NOT NULL
            );",
        )?;
        Ok(())
    }

    pub fn set_meta(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO sync_metadata (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn get_meta(&self, key: &str) -> Result<Option<String>> {
        let val = self
            .conn
            .query_row(
                "SELECT value FROM sync_metadata WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()?;
        Ok(val)
    }

    /// Inserta o actualiza metadatos remotos preservando el estado local si el MD5 sigue coincidiendo.
    pub fn upsert_remote_files(&mut self, files: &[DriveFile]) -> Result<usize> {
        let tx = self.conn.transaction()?;
        let mut count = 0usize;

        {
            let mut stmt = tx.prepare(
                "INSERT INTO tracked_items (
                    remote_id, parent_remote_id, name, is_folder, mime_type,
                    size_bytes, remote_md5, remote_mtime, sync_state
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'REMOTE_ONLY')
                ON CONFLICT(remote_id) DO UPDATE SET
                    parent_remote_id = excluded.parent_remote_id,
                    name = excluded.name,
                    is_folder = excluded.is_folder,
                    mime_type = excluded.mime_type,
                    size_bytes = excluded.size_bytes,
                    remote_md5 = excluded.remote_md5,
                    remote_mtime = excluded.remote_mtime,
                    sync_state = CASE
                        WHEN tracked_items.local_md5 IS NOT NULL
                             AND excluded.remote_md5 IS NOT NULL
                             AND tracked_items.local_md5 != excluded.remote_md5
                        THEN 'PENDING_DOWNLOAD'
                        ELSE tracked_items.sync_state
                    END",
            )?;

            for file in files {
                if file.trashed.unwrap_or(false) {
                    continue;
                }
                let parent = file.parents.as_ref().and_then(|p| p.first()).cloned();
                let is_folder = if file.is_folder() { 1i64 } else { 0i64 };
                let size_i64 = file.size_bytes().map(|s| s as i64);

                stmt.execute(params![
                    file.id,
                    parent,
                    file.name,
                    is_folder,
                    file.mime_type,
                    size_i64,
                    file.md5_checksum,
                    file.modified_time,
                ])?;
                count += 1;
            }
        }

        tx.commit()?;
        Ok(count)
    }

    pub fn remove_items(&mut self, remote_ids: &[String]) -> Result<usize> {
        if remote_ids.is_empty() {
            return Ok(0);
        }
        let tx = self.conn.transaction()?;
        let mut deleted = 0usize;

        {
            let mut stmt = tx.prepare("DELETE FROM tracked_items WHERE remote_id = ?1")?;
            for id in remote_ids {
                deleted += stmt.execute(params![id])?;
            }
        }

        tx.commit()?;
        Ok(deleted)
    }

    pub fn mark_item_synced(
        &self,
        remote_id: &str,
        local_md5: Option<&str>,
        local_mtime: i64,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE tracked_items
             SET local_md5 = ?1, local_mtime = ?2, sync_state = 'SYNCED'
             WHERE remote_id = ?3",
            params![local_md5, local_mtime, remote_id],
        )?;
        Ok(())
    }

    /// Reconstruye las rutas relativas (`Carpeta/Subcarpeta/archivo.ext`) recorriendo `parent_remote_id`.
    pub fn rebuild_relative_paths(&mut self) -> Result<()> {
        let root_id = self.get_meta("root_folder_id")?;
        let mut items_map: HashMap<String, (Option<String>, String, bool)> = HashMap::new();

        {
            let mut stmt = self.conn.prepare(
                "SELECT remote_id, parent_remote_id, name, is_folder FROM tracked_items",
            )?;
            let rows = stmt.query_map([], |row| {
                let id: String = row.get(0)?;
                let parent: Option<String> = row.get(1)?;
                let name: String = row.get(2)?;
                let is_folder: i64 = row.get(3)?;
                Ok((id, parent, name, is_folder != 0))
            })?;

            for row in rows {
                let (id, parent, name, is_folder) = row?;
                items_map.insert(id, (parent, name, is_folder));
            }
        }

        let mut resolved: Vec<(String, String)> = Vec::with_capacity(items_map.len());
        for (id, (parent_opt, name, _)) in &items_map {
            let mut segments = vec![clean_path_segment(name)];
            let mut cursor = parent_opt.clone();
            let mut depth = 0usize;

            while let Some(pid) = cursor {
                if depth >= 64 || root_id.as_deref() == Some(pid.as_str()) {
                    break;
                }
                if let Some((next_parent, folder_name, true)) = items_map.get(&pid) {
                    segments.push(clean_path_segment(folder_name));
                    cursor = next_parent.clone();
                    depth += 1;
                } else {
                    break;
                }
            }

            segments.reverse();
            resolved.push((id.clone(), segments.join("/")));
        }

        let tx = self.conn.transaction()?;
        {
            let mut stmt = tx
                .prepare("UPDATE tracked_items SET local_rel_path = ?1 WHERE remote_id = ?2")?;
            for (id, rel_path) in resolved {
                stmt.execute(params![rel_path, id])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn summary(&self) -> Result<DbSummary> {
        let mut summary = DbSummary {
            start_page_token: self.get_meta("start_page_token")?,
            ..DbSummary::default()
        };

        let (total, folders, synced, remote_only): (i64, i64, i64, i64) = self.conn.query_row(
            "SELECT
                COUNT(*),
                COALESCE(SUM(CASE WHEN is_folder = 1 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN sync_state = 'SYNCED' THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN sync_state = 'REMOTE_ONLY' THEN 1 ELSE 0 END), 0)
             FROM tracked_items",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;

        summary.total_items = total as usize;
        summary.total_folders = folders as usize;
        summary.total_files = (total - folders).max(0) as usize;
        summary.synced_items = synced as usize;
        summary.remote_only_items = remote_only as usize;
        Ok(summary)
    }

    pub fn list_tracked_items(&self, limit: usize) -> Result<Vec<TrackedItem>> {
        let mut stmt = self.conn.prepare(
            "SELECT
                remote_id, parent_remote_id, name, local_rel_path,
                is_folder, mime_type, size_bytes, remote_md5,
                local_md5, remote_mtime, sync_state
             FROM tracked_items
             ORDER BY is_folder DESC, COALESCE(local_rel_path, name) ASC
             LIMIT ?1",
        )?;

        let rows = stmt.query_map(params![limit as i64], |row| {
            let is_folder_i64: i64 = row.get(4)?;
            let size_opt: Option<i64> = row.get(6)?;
            Ok(TrackedItem {
                remote_id: row.get(0)?,
                parent_remote_id: row.get(1)?,
                name: row.get(2)?,
                local_rel_path: row.get(3)?,
                is_folder: is_folder_i64 != 0,
                mime_type: row.get(5)?,
                size_bytes: size_opt.map(|s| s.max(0) as u64),
                remote_md5: row.get(7)?,
                local_md5: row.get(8)?,
                remote_mtime: row.get(9)?,
                sync_state: row.get(10)?,
            })
        })?;

        let mut items = Vec::new();
        for item in rows {
            items.push(item?);
        }
        Ok(items)
    }
}

fn clean_path_segment(segment: &str) -> String {
    segment
        .chars()
        .map(|c| if c == '/' || c == '\\' { '_' } else { c })
        .collect()
}