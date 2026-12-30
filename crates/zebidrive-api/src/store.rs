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

/// Gestor unificado: en Linux prioriza GNOME Keyring / Secret Service (D-Bus)
/// con respaldo a archivo 0600 si no hay sesión gráfica activa.
pub struct TokenStorage {
    file_fallback: FileTokenStore,
}

impl TokenStorage {
    pub fn new_default() -> Result<Self> {
        Ok(Self {
            file_fallback: FileTokenStore::new_default()?,
        })
    }

    pub fn backend_description(&self) -> &'static str {
        #[cfg(target_os = "linux")]
        {
            "Secret Service / GNOME Keyring (con respaldo local 0600)"
        }
        #[cfg(not(target_os = "linux"))]
        {
            "Archivo local de configuración (entorno de desarrollo)"
        }
    }

    pub async fn save_tokens(&self, tokens: &StoredTokens) -> Result<()> {
        #[cfg(target_os = "linux")]
        {
            match linux_keyring::save(tokens).await {
                Ok(()) => {
                    // Si existía un tokens.json previo en disco, lo limpiamos al migrar al llavero
                    let _ = self.file_fallback.clear_tokens();
                    return Ok(());
                }
                Err(err) => {
                    eprintln!(
                        "Aviso: llavero D-Bus no disponible ({err}); guardando sesión con permisos 0600."
                    );
                }
            }
        }

        self.file_fallback.save_tokens(tokens)
    }

    pub async fn load_tokens(&self) -> Result<Option<StoredTokens>> {
        #[cfg(target_os = "linux")]
        {
            if let Ok(Some(tokens)) = linux_keyring::load().await {
                return Ok(Some(tokens));
            }
        }

        self.file_fallback.load_tokens()
    }

    pub async fn clear_tokens(&self) -> Result<()> {
        #[cfg(target_os = "linux")]
        {
            let _ = linux_keyring::clear().await;
        }

        self.file_fallback.clear_tokens()
    }
}

#[cfg(target_os = "linux")]
mod linux_keyring {
    use std::collections::HashMap;

    use super::StoredTokens;
    use crate::{ApiError, Result};

    fn token_attributes() -> HashMap<&'static str, &'static str> {
        HashMap::from([
            ("application", "zebidrive"),
            ("schema", "io.github.RootDouglas10.ZebiDrive.OAuthTokens"),
            ("account", "default"),
        ])
    }

    pub async fn save(tokens: &StoredTokens) -> Result<()> {
        let keyring = oo7::Keyring::new()
            .await
            .map_err(|e| ApiError::Keyring(e.to_string()))?;
        let payload = serde_json::to_vec(tokens)?;
        let attrs = token_attributes();
        keyring
            .create_item(
                "ZebiDrive Google OAuth Session",
                &attrs,
                payload.as_slice(),
                true,
            )
            .await
            .map_err(|e| ApiError::Keyring(e.to_string()))?;
        Ok(())
    }

    pub async fn load() -> Result<Option<StoredTokens>> {
        let keyring = oo7::Keyring::new()
            .await
            .map_err(|e| ApiError::Keyring(e.to_string()))?;
        let attrs = token_attributes();
        let items = keyring
            .search_items(&attrs)
            .await
            .map_err(|e| ApiError::Keyring(e.to_string()))?;
        let Some(item) = items.first() else {
            return Ok(None);
        };
        let secret = item
            .secret()
            .await
            .map_err(|e| ApiError::Keyring(e.to_string()))?;
        let tokens: StoredTokens = serde_json::from_slice(&*secret)?;
        Ok(Some(tokens))
    }

    pub async fn clear() -> Result<()> {
        let keyring = oo7::Keyring::new()
            .await
            .map_err(|e| ApiError::Keyring(e.to_string()))?;
        let attrs = token_attributes();
        keyring
            .delete(&attrs)
            .await
            .map_err(|e| ApiError::Keyring(e.to_string()))?;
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