pub mod db;
pub mod hash;
pub mod indexer;
pub mod queue;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("Error en API de Drive: {0}")]
    Api(#[from] zebidrive_api::ApiError),

    #[error("Error en base de datos SQLite: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("Error de sistema de archivos: {0}")]
    Io(#[from] std::io::Error),

    #[error("Fallo de integridad MD5 (local: {local}, remoto: {remote})")]
    IntegrityMismatch { local: String, remote: String },
}

pub type Result<T> = std::result::Result<T, CoreError>;