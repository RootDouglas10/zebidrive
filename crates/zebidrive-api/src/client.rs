use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::auth::{login_with_browser, now_epoch_secs, refresh_access_token};
use crate::store::{OAuthClientConfig, StoredTokens, TokenStorage};
use crate::{ApiError, Result};

const DRIVE_API_BASE: &str = "https://www.googleapis.com/drive/v3";
const DRIVE_UPLOAD_BASE: &str = "https://www.googleapis.com/upload/drive/v3";
const FILE_FIELDS: &str =
    "id,name,mimeType,size,md5Checksum,modifiedTime,parents,trashed,webViewLink";

/// Tamaño de bloque para subidas reanudables: 8 MiB (múltiplo exacto de 256 KiB exigido por Drive).
const RESUMABLE_CHUNK_SIZE: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AboutResponse {
    pub user: DriveUser,
    pub storage_quota: StorageQuota,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DriveUser {
    pub display_name: String,
    pub email_address: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageQuota {
    pub limit: Option<String>,
    pub usage: Option<String>,
    pub usage_in_drive: Option<String>,
}

impl StorageQuota {
    pub fn limit_bytes(&self) -> Option<u64> {
        self.limit.as_deref()?.parse().ok()
    }

    pub fn usage_bytes(&self) -> Option<u64> {
        self.usage.as_deref()?.parse().ok()
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileListResponse {
    pub next_page_token: Option<String>,
    pub files: Vec<DriveFile>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DriveFile {
    pub id: String,
    pub name: String,
    pub mime_type: String,
    pub size: Option<String>,
    pub md5_checksum: Option<String>,
    pub modified_time: Option<String>,
    pub parents: Option<Vec<String>>,
    pub trashed: Option<bool>,
    pub web_view_link: Option<String>,
}

impl DriveFile {
    pub fn is_folder(&self) -> bool {
        self.mime_type == "application/vnd.google-apps.folder"
    }

    pub fn is_google_workspace_doc(&self) -> bool {
        !self.is_folder() && self.mime_type.starts_with("application/vnd.google-apps.")
    }

    pub fn workspace_shortcut_extension(&self) -> &'static str {
        match self.mime_type.as_str() {
            "application/vnd.google-apps.document" => "gdoc",
            "application/vnd.google-apps.spreadsheet" => "gsheet",
            "application/vnd.google-apps.presentation" => "gslides",
            _ => "gdrive",
        }
    }

    pub fn size_bytes(&self) -> Option<u64> {
        self.size.as_deref()?.parse().ok()
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeListResponse {
    pub next_page_token: Option<String>,
    pub new_start_page_token: Option<String>,
    pub changes: Vec<DriveChange>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DriveChange {
    pub file_id: String,
    pub removed: Option<bool>,
    pub file: Option<DriveFile>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartPageTokenResponse {
    start_page_token: String,
}

#[derive(Debug, Clone)]
pub struct DownloadedItem {
    pub file: DriveFile,
    pub local_path: PathBuf,
    pub bytes_written: u64,
    pub is_workspace_shortcut: bool,
}

pub struct DriveClient {
    http: reqwest::Client,
    oauth_config: OAuthClientConfig,
    store: Arc<TokenStorage>,
}

impl DriveClient {
    pub fn new(oauth_config: OAuthClientConfig, store: Arc<TokenStorage>) -> Self {
        let http = reqwest::Client::builder()
            .user_agent(concat!("ZebiDrive/", env!("CARGO_PKG_VERSION")))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        Self {
            http,
            oauth_config,
            store,
        }
    }

    pub fn storage_backend_description(&self) -> &'static str {
        self.store.backend_description()
    }

    pub async fn login(&self) -> Result<StoredTokens> {
        let tokens = login_with_browser(&self.http, &self.oauth_config).await?;
        self.store.save_tokens(&tokens).await?;
        Ok(tokens)
    }

    pub async fn logout(&self) -> Result<()> {
        self.store.clear_tokens().await
    }

    async fn valid_access_token(&self) -> Result<String> {
        let tokens = self
            .store
            .load_tokens()
            .await?
            .ok_or(ApiError::NotAuthenticated)?;
        if !tokens.is_expired(now_epoch_secs()) {
            return Ok(tokens.access_token);
        }

        let refresh_tok = tokens
            .refresh_token
            .as_deref()
            .ok_or(ApiError::NotAuthenticated)?;

        let refreshed =
            refresh_access_token(&self.http, &self.oauth_config, refresh_tok, &tokens).await?;
        self.store.save_tokens(&refreshed).await?;
        Ok(refreshed.access_token)
    }

    pub async fn get_about(&self) -> Result<AboutResponse> {
        let token = self.valid_access_token().await?;
        let url = format!("{DRIVE_API_BASE}/about");

        let resp = self
            .http
            .get(&url)
            .bearer_auth(token)
            .query(&[(
                "fields",
                "user(displayName,emailAddress),storageQuota(limit,usage,usageInDrive)",
            )])
            .send()
            .await?;

        Self::parse_json_or_error(resp).await
    }

    pub async fn get_file_metadata(&self, file_id: &str) -> Result<DriveFile> {
        validate_drive_id(file_id)?;
        let token = self.valid_access_token().await?;
        let url = format!("{DRIVE_API_BASE}/files/{file_id}");

        let resp = self
            .http
            .get(&url)
            .bearer_auth(token)
            .query(&[("fields", FILE_FIELDS)])
            .send()
            .await?;

        Self::parse_json_or_error(resp).await
    }

    pub async fn list_files(&self, folder_id: &str, page_size: u32) -> Result<FileListResponse> {
        validate_drive_id(folder_id)?;
        let token = self.valid_access_token().await?;
        let url = format!("{DRIVE_API_BASE}/files");

        let query = format!("'{folder_id}' in parents and trashed = false");
        let page_size_str = page_size.clamp(1, 1000).to_string();
        let list_fields = format!("nextPageToken,files({FILE_FIELDS})");

        let resp = self
            .http
            .get(&url)
            .bearer_auth(token)
            .query(&[
                ("q", query.as_str()),
                ("pageSize", page_size_str.as_str()),
                ("orderBy", "folder,name"),
                ("fields", list_fields.as_str()),
            ])
            .send()
            .await?;

        Self::parse_json_or_error(resp).await
    }

    /// Lista páginas completas de archivos activos en Drive para el indexado inicial en SQLite.
    pub async fn list_all_files_page(
        &self,
        page_token: Option<&str>,
        page_size: u32,
    ) -> Result<FileListResponse> {
        let token = self.valid_access_token().await?;
        let url = format!("{DRIVE_API_BASE}/files");
        let page_size_str = page_size.clamp(1, 1000).to_string();
        let list_fields = format!("nextPageToken,files({FILE_FIELDS})");

        let mut query_params: Vec<(&str, &str)> = vec![
            ("q", "trashed = false"),
            ("pageSize", page_size_str.as_str()),
            ("fields", list_fields.as_str()),
        ];
        if let Some(pt) = page_token {
            query_params.push(("pageToken", pt));
        }

        let resp = self
            .http
            .get(&url)
            .bearer_auth(token)
            .query(&query_params)
            .send()
            .await?;

        Self::parse_json_or_error(resp).await
    }

    pub async fn get_start_page_token(&self) -> Result<String> {
        let token = self.valid_access_token().await?;
        let url = format!("{DRIVE_API_BASE}/changes/startPageToken");

        let resp = self.http.get(&url).bearer_auth(token).send().await?;
        let parsed: StartPageTokenResponse = Self::parse_json_or_error(resp).await?;
        Ok(parsed.start_page_token)
    }

    /// Consulta únicamente las diferencias ocurridas en Drive desde el último `page_token`.
    pub async fn list_changes(
        &self,
        page_token: &str,
        page_size: u32,
    ) -> Result<ChangeListResponse> {
        let token = self.valid_access_token().await?;
        let url = format!("{DRIVE_API_BASE}/changes");
        let page_size_str = page_size.clamp(1, 1000).to_string();
        let fields = format!(
            "nextPageToken,newStartPageToken,changes(fileId,removed,file({FILE_FIELDS}))"
        );

        let resp = self
            .http
            .get(&url)
            .bearer_auth(token)
            .query(&[
                ("pageToken", page_token),
                ("pageSize", page_size_str.as_str()),
                ("includeRemoved", "true"),
                ("fields", fields.as_str()),
            ])
            .send()
            .await?;

        Self::parse_json_or_error(resp).await
    }

    /// Descarga un archivo por streaming a disco (o genera un acceso directo JSON para Google Docs).
    pub async fn download_file(&self, file_id: &str, destination: &Path) -> Result<DownloadedItem> {
        let meta = self.get_file_metadata(file_id).await?;
        if meta.is_folder() {
            return Err(ApiError::InvalidOperation(format!(
                "'{}' es una carpeta; usa comandos de sincronización de directorio.",
                meta.name
            )));
        }

        let safe_name = sanitize_filename(&meta.name);

        if meta.is_google_workspace_doc() {
            let ext = meta.workspace_shortcut_extension();
            let shortcut_name = if safe_name.ends_with(&format!(".{ext}")) {
                safe_name
            } else {
                format!("{safe_name}.{ext}")
            };

            let final_path = resolve_target_path(destination, &shortcut_name);
            if let Some(parent) = final_path.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }

            let shortcut_payload = serde_json::to_vec_pretty(&serde_json::json!({
                "id": meta.id,
                "name": meta.name,
                "mime_type": meta.mime_type,
                "url": meta.web_view_link,
            }))?;
            let bytes_written = shortcut_payload.len() as u64;
            tokio::fs::write(&final_path, shortcut_payload).await?;

            return Ok(DownloadedItem {
                file: meta,
                local_path: final_path,
                bytes_written,
                is_workspace_shortcut: true,
            });
        }

        let final_path = resolve_target_path(destination, &safe_name);
        if let Some(parent) = final_path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }

        let file_label = final_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("download");
        let temp_path = final_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(format!(".{file_label}.zebidrive.part"));

        let token = self.valid_access_token().await?;
        let url = format!("{DRIVE_API_BASE}/files/{file_id}");
        let mut resp = self
            .http
            .get(&url)
            .bearer_auth(token)
            .query(&[("alt", "media")])
            .send()
            .await?;

        let status = resp.status();
        if !status.is_success() {
            let message = resp.text().await.unwrap_or_default();
            return Err(ApiError::ApiResponse {
                status: status.as_u16(),
                message,
            });
        }

        let mut bytes_written: u64 = 0;
        let mut part_file = tokio::fs::File::create(&temp_path).await?;
        while let Some(chunk) = resp.chunk().await? {
            part_file.write_all(&chunk).await?;
            bytes_written += chunk.len() as u64;
        }
        part_file.flush().await?;
        drop(part_file); // Cierra el descriptor antes de renombrar (necesario en Windows)

        tokio::fs::rename(&temp_path, &final_path).await?;

        Ok(DownloadedItem {
            file: meta,
            local_path: final_path,
            bytes_written,
            is_workspace_shortcut: false,
        })
    }

    /// Sube o actualiza un archivo local mediante Resumable Upload en bloques de 8 MiB.
    pub async fn upload_file(
        &self,
        local_path: &Path,
        parent_folder_id: &str,
        replace_file_id: Option<&str>,
    ) -> Result<DriveFile> {
        let fs_meta = tokio::fs::metadata(local_path).await?;
        if !fs_meta.is_file() {
            return Err(ApiError::InvalidOperation(format!(
                "'{}' no es un archivo regular.",
                local_path.display()
            )));
        }

        let total_size = fs_meta.len();
        let file_name = local_path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| {
                ApiError::InvalidOperation("No se pudo extraer un nombre UTF-8 válido".into())
            })?;

        let token = self.valid_access_token().await?;

        let init_req = if let Some(existing_id) = replace_file_id {
            validate_drive_id(existing_id)?;
            let url = format!("{DRIVE_UPLOAD_BASE}/files/{existing_id}");
            self.http
                .patch(&url)
                .query(&[("uploadType", "resumable"), ("fields", FILE_FIELDS)])
                .json(&serde_json::json!({ "name": file_name }))
        } else {
            validate_drive_id(parent_folder_id)?;
            let url = format!("{DRIVE_UPLOAD_BASE}/files");
            self.http
                .post(&url)
                .query(&[("uploadType", "resumable"), ("fields", FILE_FIELDS)])
                .json(&serde_json::json!({
                    "name": file_name,
                    "parents": [parent_folder_id],
                }))
        };

        let init_resp = init_req
            .bearer_auth(&token)
            .header("X-Upload-Content-Length", total_size.to_string())
            .send()
            .await?;

        let init_status = init_resp.status();
        if !init_status.is_success() {
            let message = init_resp.text().await.unwrap_or_default();
            return Err(ApiError::ApiResponse {
                status: init_status.as_u16(),
                message,
            });
        }

        let session_uri = init_resp
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
            .ok_or_else(|| {
                ApiError::InvalidOperation(
                    "Google Drive no devolvió cabecera Location para la sesión reanudable".into(),
                )
            })?;

        if total_size == 0 {
            let empty_resp = self
                .http
                .put(&session_uri)
                .header(reqwest::header::CONTENT_LENGTH, "0")
                .body(Vec::<u8>::new())
                .send()
                .await?;
            return Self::parse_json_or_error(empty_resp).await;
        }

        let mut file = tokio::fs::File::open(local_path).await?;
        let mut offset: u64 = 0;

        loop {
            let chunk = read_full_chunk(&mut file, RESUMABLE_CHUNK_SIZE).await?;
            if chunk.is_empty() {
                return Err(ApiError::InvalidOperation(
                    "El archivo local cambió de tamaño durante la subida".into(),
                ));
            }

            let chunk_len = chunk.len();
            let end = offset + (chunk_len as u64) - 1;
            let content_range = format!("bytes {offset}-{end}/{total_size}");

            let put_resp = self
                .http
                .put(&session_uri)
                .header(reqwest::header::CONTENT_LENGTH, chunk_len.to_string())
                .header(reqwest::header::CONTENT_RANGE, content_range)
                .body(chunk)
                .send()
                .await?;

            let status = put_resp.status();
            if status.as_u16() == 308 {
                offset = end + 1;
                continue;
            }

            return Self::parse_json_or_error(put_resp).await;
        }
    }

    async fn parse_json_or_error<T: serde::de::DeserializeOwned>(
        resp: reqwest::Response,
    ) -> Result<T> {
        let status = resp.status();
        if !status.is_success() {
            let message = resp.text().await.unwrap_or_default();
            return Err(ApiError::ApiResponse {
                status: status.as_u16(),
                message,
            });
        }
        Ok(resp.json().await?)
    }
}

fn validate_drive_id(id: &str) -> Result<()> {
    let valid = !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    if !valid {
        return Err(ApiError::InvalidOperation(format!(
            "Identificador de Google Drive inválido: '{id}'"
        )));
    }
    Ok(())
}

fn sanitize_filename(name: &str) -> String {
    let sanitized: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0' => '_',
            _ => c,
        })
        .collect();
    let trimmed = sanitized.trim();
    if trimmed.is_empty() {
        "archivo_sin_nombre".to_string()
    } else {
        trimmed.to_string()
    }
}

fn resolve_target_path(destination: &Path, default_name: &str) -> PathBuf {
    if destination.is_dir() {
        destination.join(default_name)
    } else {
        destination.to_path_buf()
    }
}

async fn read_full_chunk(file: &mut tokio::fs::File, max_len: usize) -> std::io::Result<Vec<u8>> {
    let mut buf = vec![0u8; max_len];
    let mut filled = 0;
    while filled < max_len {
        let n = file.read(&mut buf[filled..]).await?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    buf.truncate(filled);
    Ok(buf)
}