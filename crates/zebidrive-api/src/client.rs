use std::sync::Arc;

use serde::Deserialize;

use crate::auth::{login_with_browser, now_epoch_secs, refresh_access_token};
use crate::store::{OAuthClientConfig, StoredTokens, TokenStore};
use crate::{ApiError, Result};

const DRIVE_API_BASE: &str = "https://www.googleapis.com/drive/v3";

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

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DriveFile {
    pub id: String,
    pub name: String,
    pub mime_type: String,
    pub size: Option<String>,
    pub md5_checksum: Option<String>,
    pub modified_time: Option<String>,
}

impl DriveFile {
    pub fn is_folder(&self) -> bool {
        self.mime_type == "application/vnd.google-apps.folder"
    }

    pub fn size_bytes(&self) -> Option<u64> {
        self.size.as_deref()?.parse().ok()
    }
}

pub struct DriveClient {
    http: reqwest::Client,
    oauth_config: OAuthClientConfig,
    store: Arc<dyn TokenStore>,
}

impl DriveClient {
    pub fn new(oauth_config: OAuthClientConfig, store: Arc<dyn TokenStore>) -> Self {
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

    pub async fn login(&self) -> Result<StoredTokens> {
        let tokens = login_with_browser(&self.http, &self.oauth_config).await?;
        self.store.save_tokens(&tokens)?;
        Ok(tokens)
    }

    pub fn logout(&self) -> Result<()> {
        self.store.clear_tokens()
    }

    async fn valid_access_token(&self) -> Result<String> {
        let tokens = self.store.load_tokens()?.ok_or(ApiError::NotAuthenticated)?;
        if !tokens.is_expired(now_epoch_secs()) {
            return Ok(tokens.access_token);
        }

        let refresh_tok = tokens
            .refresh_token
            .as_deref()
            .ok_or(ApiError::NotAuthenticated)?;

        let refreshed =
            refresh_access_token(&self.http, &self.oauth_config, refresh_tok, &tokens).await?;
        self.store.save_tokens(&refreshed)?;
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

    pub async fn list_files(&self, folder_id: &str, page_size: u32) -> Result<FileListResponse> {
        let token = self.valid_access_token().await?;
        let url = format!("{DRIVE_API_BASE}/files");

        let safe_folder = folder_id.replace('\'', "");
        let query = format!("'{safe_folder}' in parents and trashed = false");
        let page_size_str = page_size.clamp(1, 1000).to_string();

        let resp = self
            .http
            .get(&url)
            .bearer_auth(token)
            .query(&[
                ("q", query.as_str()),
                ("pageSize", page_size_str.as_str()),
                ("orderBy", "folder,name"),
                (
                    "fields",
                    "nextPageToken,files(id,name,mimeType,size,md5Checksum,modifiedTime)",
                ),
            ])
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

        Ok(resp.json().await?)
    }
}