use zebidrive_api::client::{DriveClient, DriveFile};

use crate::db::StateDb;
use crate::Result;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncIndexMode {
    InitialFull,
    IncrementalDelta,
}

#[derive(Debug, Clone)]
pub struct IndexStats {
    pub mode: SyncIndexMode,
    pub upserted: usize,
    pub removed: usize,
    pub total_tracked: usize,
    pub page_token: String,
}

/// Sincroniza el índice SQLite con Google Drive:
/// - Si no hay `start_page_token`, realiza el escaneo inicial completo.
/// - Si ya existe, consulta únicamente los deltas con `changes.list`.
pub async fn sync_remote_index(client: &DriveClient, db: &mut StateDb) -> Result<IndexStats> {
    if let Some(saved_token) = db.get_meta("start_page_token")? {
        return run_incremental_delta(client, db, &saved_token).await;
    }

    run_initial_full_scan(client, db).await
}

async fn run_initial_full_scan(client: &DriveClient, db: &mut StateDb) -> Result<IndexStats> {
    // Guardamos el ID real de 'root' y capturamos el token de cambios antes de listar
    if let Ok(root_meta) = client.get_file_metadata("root").await {
        db.set_meta("root_folder_id", &root_meta.id)?;
    }
    let initial_change_token = client.get_start_page_token().await?;

    let mut page_token: Option<String> = None;
    let mut upserted = 0usize;

    loop {
        let resp = client
            .list_all_files_page(page_token.as_deref(), 500)
            .await?;
        upserted += db.upsert_remote_files(&resp.files)?;

        match resp.next_page_token {
            Some(next) if !next.is_empty() => page_token = Some(next),
            _ => break,
        }
    }

    db.rebuild_relative_paths()?;
    db.set_meta("start_page_token", &initial_change_token)?;
    let summary = db.summary()?;

    Ok(IndexStats {
        mode: SyncIndexMode::InitialFull,
        upserted,
        removed: 0,
        total_tracked: summary.total_items,
        page_token: initial_change_token,
    })
}

async fn run_incremental_delta(
    client: &DriveClient,
    db: &mut StateDb,
    start_token: &str,
) -> Result<IndexStats> {
    let mut cursor = start_token.to_string();
    let mut new_start_token = start_token.to_string();
    let mut upserted = 0usize;
    let mut removed = 0usize;

    loop {
        let resp = client.list_changes(&cursor, 500).await?;

        let mut batch_upsert: Vec<DriveFile> = Vec::new();
        let mut batch_remove: Vec<String> = Vec::new();

        for change in resp.changes {
            let is_removed = change.removed.unwrap_or(false)
                || change
                    .file
                    .as_ref()
                    .and_then(|f| f.trashed)
                    .unwrap_or(false);

            if is_removed {
                batch_remove.push(change.file_id);
            } else if let Some(file) = change.file {
                batch_upsert.push(file);
            }
        }

        if !batch_upsert.is_empty() {
            upserted += db.upsert_remote_files(&batch_upsert)?;
        }
        if !batch_remove.is_empty() {
            removed += db.remove_items(&batch_remove)?;
        }

        if let Some(nst) = resp.new_start_page_token {
            new_start_token = nst;
        }

        match resp.next_page_token {
            Some(next) if !next.is_empty() => cursor = next,
            _ => break,
        }
    }

    if upserted > 0 || removed > 0 {
        db.rebuild_relative_paths()?;
    }
    db.set_meta("start_page_token", &new_start_token)?;
    let summary = db.summary()?;

    Ok(IndexStats {
        mode: SyncIndexMode::IncrementalDelta,
        upserted,
        removed,
        total_tracked: summary.total_items,
        page_token: new_start_token,
    })
}