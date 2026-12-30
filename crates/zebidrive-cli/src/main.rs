use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use zebidrive_api::client::DriveClient;
use zebidrive_api::store::{OAuthClientConfig, TokenStorage};
use zebidrive_core::db::StateDb;
use zebidrive_core::hash::{compute_file_md5, file_mtime_epoch_secs};
use zebidrive_core::indexer::{sync_remote_index, SyncIndexMode};
use zebidrive_core::CoreError;

#[derive(Parser)]
#[command(
    name = "zebidrive",
    version,
    about = "ZebiDrive — Cliente nativo de Google Drive para Linux"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Configura las credenciales OAuth 2.0 (Client ID de Google Cloud)
    Auth {
        #[command(subcommand)]
        command: AuthCommands,
    },
    /// Inicia sesión en Google Drive usando OAuth 2.0 PKCE en el navegador
    Login,
    /// Muestra la cuenta conectada, el almacén de credenciales y el espacio usado
    Whoami,
    /// Lista archivos y carpetas directamente desde Google Drive
    Ls {
        /// ID de la carpeta en Drive ('root' por defecto)
        #[arg(long, default_value = "root")]
        folder_id: String,

        /// Cantidad máxima de elementos a mostrar
        #[arg(short, long, default_value_t = 25)]
        limit: u32,
    },
    /// Sincroniza el índice local SQLite (completo la primera vez, Delta Sync después)
    Index,
    /// Consulta el estado e inventario local en SQLite sin hacer peticiones de red
    Status {
        /// Cantidad máxima de rutas indexadas a listar
        #[arg(short, long, default_value_t = 30)]
        limit: usize,
    },
    /// Sube un archivo local a Google Drive (Resumable Upload + verificación MD5)
    Push {
        /// Ruta del archivo local que deseas subir
        local_path: PathBuf,

        /// ID de la carpeta destino en Drive ('root' por defecto)
        #[arg(long, default_value = "root")]
        folder_id: String,

        /// ID de un archivo existente en Drive si deseas reemplazar su contenido
        #[arg(long)]
        replace_id: Option<String>,
    },
    /// Descarga un archivo de Google Drive por su ID (streaming + verificación MD5)
    Pull {
        /// ID del archivo en Google Drive (visible con `zebidrive ls` o `status`)
        file_id: String,

        /// Carpeta o ruta destino local (directorio actual por defecto)
        #[arg(default_value = ".")]
        destination: PathBuf,
    },
    /// Cierra la sesión local y elimina los tokens del llavero / disco
    Logout,
}

#[derive(Subcommand)]
enum AuthCommands {
    /// Guarda tu Client ID (y Client Secret opcional) localmente
    Setup {
        #[arg(long, env = "ZEBIDRIVE_CLIENT_ID")]
        client_id: String,

        #[arg(long, env = "ZEBIDRIVE_CLIENT_SECRET")]
        client_secret: Option<String>,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    if let Err(err) = run(cli).await {
        eprintln!("Error: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

async fn run(cli: Cli) -> zebidrive_core::Result<()> {
    match cli.command {
        Commands::Auth {
            command:
                AuthCommands::Setup {
                    client_id,
                    client_secret,
                },
        } => {
            let cfg = OAuthClientConfig {
                client_id: client_id.trim().to_string(),
                client_secret: client_secret
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty()),
            };
            let path = cfg.save()?;
            println!("Credenciales OAuth guardadas en: {}", path.display());
        }

        Commands::Login => {
            let client = build_client()?;
            client.login().await?;
            let about = client.get_about().await?;
            println!(
                "Sesión iniciada como {} <{}>",
                about.user.display_name, about.user.email_address
            );
            println!("Custodia de sesión: {}", client.storage_backend_description());
        }

        Commands::Whoami => {
            let client = build_client()?;
            let about = client.get_about().await?;
            println!(
                "Cuenta:   {} <{}>",
                about.user.display_name, about.user.email_address
            );
            println!("Custodia: {}", client.storage_backend_description());
            if let Some(used) = about.storage_quota.usage_bytes() {
                match about.storage_quota.limit_bytes() {
                    Some(limit) => println!(
                        "Espacio:  {} usados de {}",
                        format_bytes(used),
                        format_bytes(limit)
                    ),
                    None => println!("Espacio:  {} usados (plan sin límite fijo)", format_bytes(used)),
                }
            }
        }

        Commands::Ls { folder_id, limit } => {
            let client = build_client()?;
            let list = client.list_files(&folder_id, limit).await?;
            if list.files.is_empty() {
                println!("(Carpeta vacía)");
                return Ok(());
            }

            println!("{:<7} {:>10}  {:<34}  {}", "TIPO", "TAMAÑO", "ID", "NOMBRE");
            println!("{}", "-".repeat(85));
            for file in list.files {
                let kind = if file.is_folder() {
                    "[DIR]"
                } else if file.is_google_workspace_doc() {
                    "[DOC]"
                } else {
                    "[FILE]"
                };
                let size = file
                    .size_bytes()
                    .map(format_bytes)
                    .unwrap_or_else(|| "-".to_string());
                println!("{:<7} {:>10}  {:<34}  {}", kind, size, file.id, file.name);
            }
        }

        Commands::Index => {
            let client = build_client()?;
            let mut db = StateDb::open_default()?;
            let stats = sync_remote_index(&client, &mut db).await?;

            let mode_label = match stats.mode {
                SyncIndexMode::InitialFull => "Escaneo inicial completo",
                SyncIndexMode::IncrementalDelta => "Delta Sync incremental (changes.list)",
            };

            println!("Modo:              {mode_label}");
            println!("Base de datos:     {}", db.path().display());
            println!("Actualizados:      {}", stats.upserted);
            println!("Eliminados:        {}", stats.removed);
            println!("Total rastreados:  {}", stats.total_tracked);
            println!("Nuevo pageToken:   {}", stats.page_token);
        }

        Commands::Status { limit } => {
            let db = StateDb::open_default()?;
            let summary = db.summary()?;

            println!("Base de datos SQLite: {}", db.path().display());
            println!(
                "Token Delta Sync:     {}",
                summary
                    .start_page_token
                    .as_deref()
                    .unwrap_or("(sin indexar aún — ejecuta `zebidrive index`)")
            );
            println!(
                "Inventario:           {} elementos ({} carpetas, {} archivos)",
                summary.total_items, summary.total_folders, summary.total_files
            );
            println!(
                "Estados locales:      {} SYNCED | {} REMOTE_ONLY",
                summary.synced_items, summary.remote_only_items
            );

            let items = db.list_tracked_items(limit)?;
            if !items.is_empty() {
                println!(
                    "\n{:<14} {:<7} {:<34}  {}",
                    "ESTADO", "TIPO", "ID", "RUTA RELATIVA"
                );
                println!("{}", "-".repeat(88));
                for item in items {
                    let kind = if item.is_folder { "[DIR]" } else { "[FILE]" };
                    let path = item.local_rel_path.as_deref().unwrap_or(&item.name);
                    println!(
                        "{:<14} {:<7} {:<34}  {}",
                        item.sync_state, kind, item.remote_id, path
                    );
                }
            }
        }

        Commands::Push {
            local_path,
            folder_id,
            replace_id,
        } => {
            let client = build_client()?;
            let local_md5 = compute_file_md5(&local_path)?;
            let local_mtime = file_mtime_epoch_secs(&local_path)?;

            println!("Subiendo '{}' (MD5: {local_md5})...", local_path.display());
            let uploaded = client
                .upload_file(&local_path, &folder_id, replace_id.as_deref())
                .await?;

            if let Some(remote_md5) = uploaded.md5_checksum.as_deref() {
                if !remote_md5.eq_ignore_ascii_case(&local_md5) {
                    return Err(CoreError::IntegrityMismatch {
                        local: local_md5,
                        remote: remote_md5.to_string(),
                    });
                }
            }

            let mut db = StateDb::open_default()?;
            db.upsert_remote_files(std::slice::from_ref(&uploaded))?;
            db.mark_item_synced(&uploaded.id, Some(&local_md5), local_mtime)?;
            db.rebuild_relative_paths()?;

            println!(
                "Subida completada y verificada: '{}' (ID: {})",
                uploaded.name, uploaded.id
            );
        }

        Commands::Pull {
            file_id,
            destination,
        } => {
            let client = build_client()?;
            let result = client.download_file(&file_id, &destination).await?;

            let mut verified_md5: Option<String> = None;
            if !result.is_workspace_shortcut {
                let local_md5 = compute_file_md5(&result.local_path)?;
                if let Some(remote_md5) = result.file.md5_checksum.as_deref() {
                    if !remote_md5.eq_ignore_ascii_case(&local_md5) {
                        return Err(CoreError::IntegrityMismatch {
                            local: local_md5,
                            remote: remote_md5.to_string(),
                        });
                    }
                }
                verified_md5 = Some(local_md5);
            }

            let local_mtime = file_mtime_epoch_secs(&result.local_path)?;
            let mut db = StateDb::open_default()?;
            db.upsert_remote_files(std::slice::from_ref(&result.file))?;
            db.mark_item_synced(&result.file.id, verified_md5.as_deref(), local_mtime)?;
            db.rebuild_relative_paths()?;

            if result.is_workspace_shortcut {
                println!(
                    "Acceso directo de Google Workspace guardado en: {}",
                    result.local_path.display()
                );
            } else {
                println!(
                    "Descargado y verificado ({}): {}",
                    format_bytes(result.bytes_written),
                    result.local_path.display()
                );
            }
        }

        Commands::Logout => {
            let store = TokenStorage::new_default()?;
            store.clear_tokens().await?;
            println!("Sesión local eliminada correctamente.");
        }
    }

    Ok(())
}

fn build_client() -> zebidrive_api::Result<DriveClient> {
    let config = OAuthClientConfig::load()?;
    let store = Arc::new(TokenStorage::new_default()?);
    Ok(DriveClient::new(config, store))
}

fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;

    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.2} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}