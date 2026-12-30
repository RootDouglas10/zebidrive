pub mod auth;
pub mod client;
pub mod store;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum ApiError {
    #[error("Error de red o HTTP: {0}")]
    Http(#[from] reqwest::Error),

    #[error("Error de entrada/salida local: {0}")]
    Io(#[from] std::io::Error),

    #[error("Error procesando JSON: {0}")]
    Json(#[from] serde_json::Error),

    #[error("URL inválida: {0}")]
    Url(#[from] url::ParseError),

    #[error("Faltan credenciales OAuth. Ejecuta `zebidrive auth setup` primero.")]
    MissingCredentials,

    #[error("No hay sesión activa. Ejecuta `zebidrive login` para conectar tu cuenta.")]
    NotAuthenticated,

    #[error("Error en autenticación OAuth: {0}")]
    OAuth(String),

    #[error("Error accediendo al llavero del sistema: {0}")]
    Keyring(String),

    #[error("Operación no válida: {0}")]
    InvalidOperation(String),

    #[error("Google Drive API devolvió un error (HTTP {status}): {message}")]
    ApiResponse { status: u16, message: String },
}

pub type Result<T> = std::result::Result<T, ApiError>;