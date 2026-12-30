use std::process::ExitCode;
use std::sync::Arc;

use clap::{Parser, Subcommand};
use zebidrive_api::client::DriveClient;
use zebidrive_api::store::{FileTokenStore, OAuthClientConfig, TokenStore};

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
    /// Muestra la cuenta conectada y el espacio usado en Google Drive
    Whoami,
    /// Lista archivos y carpetas de Google Drive
    Ls {
        /// ID de la carpeta en Drive ('root' por defecto)
        #[arg(long, default_value = "root")]
        folder_id: String,

        /// Cantidad máxima de elementos a mostrar
        #[arg(short, long, default_value_t = 25)]
        limit: u32,
    },
    /// Cierra la sesión local y elimina los tokens guardados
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

async fn run(cli: Cli) -> zebidrive_api::Result<()> {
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
        }

        Commands::Whoami => {
            let client = build_client()?;
            let about = client.get_about().await?;
            println!(
                "Cuenta:  {} <{}>",
                about.user.display_name, about.user.email_address
            );
            if let Some(used) = about.storage_quota.usage_bytes() {
                match about.storage_quota.limit_bytes() {
                    Some(limit) => {
                        println!(
                            "Espacio: {} usados de {}",
                            format_bytes(used),
                            format_bytes(limit)
                        );
                    }
                    None => println!("Espacio: {} usados (plan sin límite fijo)", format_bytes(used)),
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

            println!("{:<10} {:>10}  {}", "TIPO", "TAMAÑO", "NOMBRE");
            println!("{}", "-".repeat(60));
            for file in list.files {
                let kind = if file.is_folder() { "[DIR]" } else { "[FILE]" };
                let size = file
                    .size_bytes()
                    .map(format_bytes)
                    .unwrap_or_else(|| "-".to_string());
                println!("{:<10} {:>10}  {}", kind, size, file.name);
            }
        }

        Commands::Logout => {
            let store = FileTokenStore::new_default()?;
            store.clear_tokens()?;
            println!("Sesión local cerrada correctamente.");
        }
    }

    Ok(())
}

fn build_client() -> zebidrive_api::Result<DriveClient> {
    let config = OAuthClientConfig::load()?;
    let store = Arc::new(FileTokenStore::new_default()?);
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