use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use notify::{Config, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::mpsc;
use zebidrive_api::client::DriveClient;
use zebidrive_api::store::{OAuthClientConfig, TokenStorage};
use zebidrive_core::db::StateDb;
use zebidrive_core::hash::{compute_file_md5, file_mtime_epoch_secs};
use zebidrive_core::indexer::sync_remote_index;
use zebidrive_core::queue::{
    build_conflict_path, default_sync_root_dir, should_ignore_rel_path, QueueOp,
};

#[derive(Parser)]
#[command(
    name = "zebidrived",
    version,
    about = "Demonio de sincronización en segundo plano para ZebiDrive"
)]
struct Args {
    /// Carpeta local a sincronizar (por defecto ~/ZebiDrive)
    #[arg(long)]
    sync_dir: Option<PathBuf>,

    /// Intervalo en segundos entre ciclos de Delta Sync remotos
    #[arg(long, default_value_t = 30)]
    poll_secs: u64,

    /// Ejecuta un único ciclo de sincronización y sale
    #[arg(long)]
    once: bool,
}

#[tokio::main]
async fn main() -> ExitCode {
    let args = Args::parse();
    if let Err(err) = run(args).await {
        eprintln!("[zebidrived] Error fatal: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

async fn run(args: Args) -> zebidrive_core::Result<()> {
    let sync_root = match args.sync_dir {
        Some(p) => p,
        None => default_sync_root_dir()?,
    };
    tokio::fs::create_dir_all(&sync_root).await?;

    let oauth = OAuthClientConfig::load()?;
    let store = Arc::new(TokenStorage::new_default()?);
    let client = DriveClient::new(oauth, store);

    let (tx, mut rx) = mpsc::unbounded_channel::<PathBuf>();
    let _watcher =
        start_watcher(&sync_root, tx).map_err(|e| std::io::Error::other(e.to_string()))?;

    println!(
        "[zebidrived] Iniciando en '{}' (intervalo Delta Sync: {}s)",
        sync_root.display(),
        args.poll_secs
    );

    let mut poll_timer = tokio::time::interval(Duration::from_secs(args.poll_secs.max(5)));

    loop {
        tokio::select! {
            _ = poll_timer.tick() => {
                if let Err(e) = sync_cycle(&client, &sync_root).await {
                    eprintln!("[zebidrived] Aviso en ciclo remoto: {e}");
                }
            }
            Some(changed_path) = rx.recv() => {
                enqueue_local_change(&sync_root, &changed_path);
                if let Err(e) = drain_queue(&client, &sync_root).await {
                    eprintln!("[zebidrived] Aviso drenando cola: {e}");
                }
            }
            _ = tokio::signal::ctrl_c() => {
                println!("[zebidrived] Señal de apagado recibida. Saliendo limpio.");
                break;
            }
        }

        if args.once {
            break;
        }
    }

    Ok(())
}

fn start_watcher(
    root: &Path,
    tx: mpsc::UnboundedSender<PathBuf>,
) -> std::result::Result<RecommendedWatcher, notify::Error> {
    let mut watcher = RecommendedWatcher::new(
        move |res: notify::Result<notify::Event>| {
            if let Ok(event) = res {
                let relevant = matches!(
                    event.kind,
                    EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
                );
                if relevant {
                    for p in event.paths {
                        let _ = tx.send(p);
                    }
                }
            }
        },
        Config::default(),
    )?;
    watcher.watch(root, RecursiveMode::Recursive)?;
    Ok(watcher)
}

fn enqueue_local_change(sync_root: &Path, path: &Path) {
    let Ok(rel) = path.strip_prefix(sync_root) else {
        return;
    };
    let rel_str = rel.to_string_lossy().replace('\\', "/");
    if should_ignore_rel_path(&rel_str) {
        return;
    }

    let Ok(db) = StateDb::open_default() else {
        return;
    };

    if path.exists() && path.is_file() {
        let existing_id = db.find_remote_id_by_rel_path(&rel_str).ok().flatten();
        let _ = db.enqueue_task(existing_id.as_deref(), &rel_str, QueueOp::Upload);
    }
}

async fn sync_cycle(client: &DriveClient, sync_root: &Path) -> zebidrive_core::Result<()> {
    let mut db = StateDb::open_default()?;
    let stats = sync_remote_index(client, &mut db).await?;
    println!(
        "[zebidrived] Delta Sync: +{} actualizados, -{} eliminados (total: {})",
        stats.upserted, stats.removed, stats.total_tracked
    );

    let items = db.list_tracked_items(500)?;
    for item in items {
        if item.is_folder {
            continue;
        }
        let rel = item.local_rel_path.unwrap_or_else(|| item.name.clone());
        if should_ignore_rel_path(&rel) {
            continue;
        }
        let local_path = sync_root.join(rel.replace('/', std::path::MAIN_SEPARATOR_STR));

        let needs_download = item.sync_state == "REMOTE_ONLY"
            || item.sync_state == "PENDING_DOWNLOAD"
            || !local_path.exists();

        if needs_download {
            if local_path.exists() {
                if let (Some(remote_md5), Ok(local_md5)) =
                    (item.remote_md5.as_deref(), compute_file_md5(&local_path))
                {
                    if item.local_md5.as_deref() != Some(local_md5.as_str())
                        && !remote_md5.eq_ignore_ascii_case(&local_md5)
                    {
                        let conflict_path = build_conflict_path(&local_path);
                        let _ = tokio::fs::copy(&local_path, &conflict_path).await;
                        println!(
                            "[zebidrived] Conflicto detectado; copia guardada en '{}'",
                            conflict_path.display()
                        );
                    }
                }
            }
            db.enqueue_task(Some(&item.remote_id), &rel, QueueOp::Download)?;
        }
    }

    drop(db);
    drain_queue(client, sync_root).await
}

async fn drain_queue(client: &DriveClient, sync_root: &Path) -> zebidrive_core::Result<()> {
    let db = StateDb::open_default()?;
    let tasks = db.next_ready_tasks(20)?;
    drop(db);

    for task in tasks {
        let local_path = sync_root.join(
            task.local_rel_path
                .replace('/', std::path::MAIN_SEPARATOR_STR),
        );

        let res: zebidrive_core::Result<()> = match task.operation {
            QueueOp::Upload => {
                if !local_path.exists() {
                    Ok(())
                } else {
                    let md5 = compute_file_md5(&local_path)?;
                    let mtime = file_mtime_epoch_secs(&local_path)?;

                    let known_local_md5 = {
                        let db = StateDb::open_default()?;
                        task.remote_id
                            .as_deref()
                            .and_then(|id| db.get_local_md5(id).ok().flatten())
                    };
                    if known_local_md5.as_deref() == Some(md5.as_str()) {
                        Ok(())
                    } else {
                        let uploaded = client
                            .upload_file(&local_path, "root", task.remote_id.as_deref())
                            .await?;
                        let mut db = StateDb::open_default()?;
                        db.upsert_remote_files(std::slice::from_ref(&uploaded))?;
                        db.mark_item_synced(&uploaded.id, Some(&md5), mtime)?;
                        db.rebuild_relative_paths()?;
                        println!(
                            "[zebidrived] Subido '{}' ({})",
                            task.local_rel_path, uploaded.id
                        );
                        Ok(())
                    }
                }
            }
            QueueOp::Download => {
                if let Some(id) = task.remote_id.as_deref() {
                    let parent = local_path.parent().unwrap_or(sync_root);
                    tokio::fs::create_dir_all(parent).await?;
                    let dl = client.download_file(id, &local_path).await?;
                    let md5 = if dl.is_workspace_shortcut {
                        None
                    } else {
                        Some(compute_file_md5(&dl.local_path)?)
                    };
                    let mtime = file_mtime_epoch_secs(&dl.local_path)?;
                    let mut db = StateDb::open_default()?;
                    db.upsert_remote_files(std::slice::from_ref(&dl.file))?;
                    db.mark_item_synced(&dl.file.id, md5.as_deref(), mtime)?;
                    db.rebuild_relative_paths()?;
                    println!(
                        "[zebidrived] Descargado '{}' ({} bytes)",
                        task.local_rel_path, dl.bytes_written
                    );
                }
                Ok(())
            }
            QueueOp::Trash => Ok(()),
        };

        let db = StateDb::open_default()?;
        match res {
            Ok(()) => db.complete_task(task.id)?,
            Err(e) => {
                eprintln!(
                    "[zebidrived] Reintento programado para '{}' (intento {}): {e}",
                    task.local_rel_path,
                    task.retry_count + 1
                );
                db.fail_task(task.id, &e.to_string())?;
            }
        }
    }

    Ok(())
}