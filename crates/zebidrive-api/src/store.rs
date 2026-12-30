use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{ApiError, Result};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthClientConfig {
    pub client_id: String,
    pub client_secret: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredTokens {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at_epoch_secs: u64,
    pub token_type: String,
}

impl StoredTokens {
    /// Considera el token próximo a expirar 60 segundos antes del límite.
    pub fn is_expired(&self, now_epoch_secs: u64) -> bool {
        now_epoch_secs.saturating_add(60) >= self.expires_at_epoch_secs
    }
}

pub trait TokenStore: Send + Sync {
    fn save_tokens(&self, tokens: &StoredTokens) -> Result<()>;
    fn load_tokens(&self) -> Result<Option<StoredTokens>>;
    fn clear_tokens(&self) -> Result<()>;
}

pub fn app_config_dir() -> Result<PathBuf> {
    let base = dirs::config_dir().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "No se pudo determinar el directorio de configuración del usuario",
        )
    })?;
    Ok(base.join("zebidrive"))
}

impl OAuthClientConfig {
    /// Prioriza variables de entorno para desarrollo y cae al archivo local si no existen.
    pub fn load() -> Result<Self> {
        if let Ok(client_id) = std::env::var("ZEBIDRIVE_CLIENT_ID") {
            let trimmed = client_id.trim().to_string();
            if !trimmed.is_empty() {
                let client_secret = std::env::var("ZEBIDRIVE_CLIENT_SECRET")
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                return Ok(Self {
                    client_id: trimmed,
                    client_secret,
                });
            }
        }

        let path = app_config_dir()?.join("oauth_client.json");
        if !path.exists() {
            return Err(ApiError::MissingCredentials);
        }
        let raw = fs::read_to_string(path)?;
        Ok(serde_json::from_str(&raw)?)
    }

    pub fn save(&self) -> Result<PathBuf> {
        let path = app_config_dir()?.join("oauth_client.json");
        let payload = serde_json::to_vec_pretty(self)?;
        write_private_file(&path, &payload)?;
        Ok(path)
    }
}

pub struct FileTokenStore {
    path: PathBuf,
}

impl FileTokenStore {
    pub fn new_default() -> Result<Self> {
        Ok(Self {
            path: app_config_dir()?.join("tokens.json"),
        })
    }
}

impl TokenStore for FileTokenStore {
    fn save_tokens(&self, tokens: &StoredTokens) -> Result<()> {
        let payload = serde_json::to_vec_pretty(tokens)?;
        write_private_file(&self.path, &payload)?;
        Ok(())
    }

    fn load_tokens(&self) -> Result<Option<StoredTokens>> {
        if !self.path.exists() {
            return Ok(None);
        }
        let raw = fs::read_to_string(&self.path)?;
        let tokens = serde_json::from_str(&raw)?;
        Ok(Some(tokens))
    }

    fn clear_tokens(&self) -> Result<()> {
        if self.path.exists() {
            fs::remove_file(&self.path)?;
        }
        Ok(())
    }
}

fn write_private_file(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, contents)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = fs::Permissions::from_mode(0o600);
        fs::set_permissions(path, perms)?;
    }

    Ok(())
}