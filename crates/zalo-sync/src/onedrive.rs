//! Pure-Rust OneDrive (Microsoft Graph API v1.0) `BlobStore` backend.
//!
//! Works with both Personal OneDrive and Microsoft 365 / Business 5TB accounts!
//! - Files <= 4 MiB: single-request path-addressed PUT (`root:/{root}/{key}:/content`)
//! - Files > 4 MiB: automatic resumable upload session (`createUploadSession`, 5 MiB chunks)
//! - Automatic OAuth2 access token refresh via stored `refresh_token`.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Result};
use chrono::Utc;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

use crate::blob_store::BlobStore;
use crate::oauth::{refresh_access_token, url_encode, OAuthProvider};

const GRAPH_BASE: &str = "https://graph.microsoft.com/v1.0";
const SIMPLE_UPLOAD_LIMIT: usize = 4 * 1024 * 1024;
/// Microsoft Graph upload sessions require chunk sizes to be multiples of 320 KiB.
const UPLOAD_CHUNK_SIZE: usize = 16 * 320 * 1024; // 5 MiB

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OneDriveConfig {
    pub client_id: String,
    #[serde(default)]
    pub client_secret: String,
    pub refresh_token: String,
    pub root_folder: String,
}

#[derive(Debug, Default)]
struct TokenState {
    access_token: String,
    refresh_token: String,
    expires_at_ms: i64,
}

#[derive(Clone)]
pub struct OneDriveBlobStore {
    cfg: OneDriveConfig,
    http: Client,
    token: Arc<RwLock<TokenState>>,
}

#[derive(Debug, Deserialize)]
struct GraphChildrenResp {
    #[serde(default)]
    value: Vec<GraphDriveItem>,
    #[serde(rename = "@odata.nextLink")]
    next_link: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GraphDriveItem {
    name: String,
    folder: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct UploadSessionResp {
    #[serde(rename = "uploadUrl")]
    upload_url: String,
}

impl OneDriveBlobStore {
    pub fn new(cfg: OneDriveConfig) -> Result<Self> {
        if cfg.client_id.trim().is_empty() || cfg.refresh_token.trim().is_empty() {
            bail!("Thiếu Client ID hoặc Refresh Token cho OneDrive.");
        }
        let http = Client::builder().timeout(Duration::from_secs(120)).build()?;
        let initial = TokenState {
            access_token: String::new(),
            refresh_token: cfg.refresh_token.clone(),
            expires_at_ms: 0,
        };
        Ok(Self {
            cfg,
            http,
            token: Arc::new(RwLock::new(initial)),
        })
    }

    pub async fn latest_refresh_token(&self) -> String {
        self.token.read().await.refresh_token.clone()
    }

    /// Verify OneDrive connectivity and return `(display_name, total_bytes, used_bytes)` if available.
    pub async fn probe_drive_quota(&self) -> Result<(String, u64, u64)> {
        let tok = self.valid_access_token().await?;
        let resp = self
            .http
            .get(format!("{GRAPH_BASE}/me/drive?$select=owner,quota"))
            .bearer_auth(&tok)
            .send()
            .await?;
        if !resp.status().is_success() {
            let st = resp.status();
            let txt = resp.text().await.unwrap_or_default();
            bail!("Kiểm tra OneDrive thất bại ({st}): {txt}");
        }
        let json: serde_json::Value = resp.json().await?;
        let owner = json["owner"]["user"]["displayName"]
            .as_str()
            .unwrap_or("OneDrive")
            .to_string();
        let total = json["quota"]["total"].as_u64().unwrap_or(0);
        let used = json["quota"]["used"].as_u64().unwrap_or(0);
        Ok((owner, total, used))
    }

    async fn valid_access_token(&self) -> Result<String> {
        let now_ms = Utc::now().timestamp_millis();
        {
            let guard = self.token.read().await;
            if !guard.access_token.is_empty() && guard.expires_at_ms > now_ms {
                return Ok(guard.access_token.clone());
            }
        }
        let mut guard = self.token.write().await;
        if !guard.access_token.is_empty() && guard.expires_at_ms > now_ms {
            return Ok(guard.access_token.clone());
        }
        let secret_opt = if self.cfg.client_secret.trim().is_empty() {
            None
        } else {
            Some(self.cfg.client_secret.as_str())
        };
        let refreshed = refresh_access_token(
            &self.http,
            OAuthProvider::OneDrive,
            &self.cfg.client_id,
            secret_opt,
            &guard.refresh_token,
        )
        .await?;
        guard.access_token = refreshed.access_token.clone();
        guard.expires_at_ms = refreshed.expires_at_ms;
        if let Some(new_rt) = refreshed.refresh_token {
            if !new_rt.trim().is_empty() {
                guard.refresh_token = new_rt;
            }
        }
        Ok(refreshed.access_token)
    }

    fn item_path_encoded(&self, key: &str) -> String {
        let root = self.cfg.root_folder.trim().trim_matches('/');
        let root = if root.is_empty() {
            "ZaloRust_E2EE_Vault"
        } else {
            root
        };
        let clean_key = key.trim_matches('/');
        let full = if clean_key.is_empty() {
            root.to_string()
        } else {
            format!("{root}/{clean_key}")
        };
        full.split('/')
            .map(url_encode)
            .collect::<Vec<_>>()
            .join("/")
    }

    async fn put_chunked(&self, tok: &str, encoded_path: &str, data: &[u8]) -> Result<()> {
        let sess_url = format!("{GRAPH_BASE}/me/drive/root:/{encoded_path}:/createUploadSession");
        let resp = self
            .http
            .post(&sess_url)
            .bearer_auth(tok)
            .json(&serde_json::json!({
                "item": { "@microsoft.graph.conflictBehavior": "replace" }
            }))
            .send()
            .await?;
        if !resp.status().is_success() {
            let st = resp.status();
            let txt = resp.text().await.unwrap_or_default();
            bail!("OneDrive createUploadSession failed ({st}): {txt}");
        }
        let sess: UploadSessionResp = resp.json().await?;
        let total = data.len();
        let mut offset = 0usize;
        while offset < total {
            let end = (offset + UPLOAD_CHUNK_SIZE).min(total);
            let chunk = &data[offset..end];
            let range = format!("bytes {offset}-{}/{total}", end - 1);
            let put_resp = self
                .http
                .put(&sess.upload_url)
                .header("Content-Range", range)
                .body(chunk.to_vec())
                .send()
                .await?;
            if !put_resp.status().is_success() {
                let st = put_resp.status();
                let txt = put_resp.text().await.unwrap_or_default();
                bail!("OneDrive chunk PUT failed ({st}): {txt}");
            }
            offset = end;
        }
        Ok(())
    }
}

impl BlobStore for OneDriveBlobStore {
    async fn put(&self, key: &str, data: &[u8]) -> Result<()> {
        let tok = self.valid_access_token().await?;
        let encoded_path = self.item_path_encoded(key);

        if data.len() > SIMPLE_UPLOAD_LIMIT {
            return self.put_chunked(&tok, &encoded_path, data).await;
        }

        let url = format!("{GRAPH_BASE}/me/drive/root:/{encoded_path}:/content");
        let resp = self
            .http
            .put(&url)
            .bearer_auth(&tok)
            .header("Content-Type", "application/octet-stream")
            .body(data.to_vec())
            .send()
            .await?;
        if !resp.status().is_success() {
            let st = resp.status();
            let txt = resp.text().await.unwrap_or_default();
            bail!("OneDrive PUT {key} failed ({st}): {txt}");
        }
        Ok(())
    }

    async fn get(&self, key: &str) -> Result<Option<Vec<u8>>> {
        let tok = self.valid_access_token().await?;
        let encoded_path = self.item_path_encoded(key);
        let url = format!("{GRAPH_BASE}/me/drive/root:/{encoded_path}:/content");
        let resp = self.http.get(&url).bearer_auth(&tok).send().await?;
        if resp.status().as_u16() == 404 {
            return Ok(None);
        }
        if !resp.status().is_success() {
            bail!("OneDrive GET {key} failed ({})", resp.status());
        }
        Ok(Some(resp.bytes().await?.to_vec()))
    }

    async fn exists(&self, key: &str) -> Result<bool> {
        let tok = self.valid_access_token().await?;
        let encoded_path = self.item_path_encoded(key);
        let url = format!("{GRAPH_BASE}/me/drive/root:/{encoded_path}?$select=id");
        let resp = self.http.get(&url).bearer_auth(&tok).send().await?;
        Ok(resp.status().is_success())
    }

    async fn list_prefix(&self, prefix: &str) -> Result<Vec<String>> {
        let tok = self.valid_access_token().await?;
        let clean_prefix = prefix.trim_matches('/');
        let mut out = Vec::new();
        let mut stack = vec![clean_prefix.to_string()];

        while let Some(dir_rel) = stack.pop() {
            let encoded = self.item_path_encoded(&dir_rel);
            let mut next_url = Some(format!(
                "{GRAPH_BASE}/me/drive/root:/{encoded}:/children?$select=name,folder&$top=200"
            ));
            while let Some(url) = next_url.take() {
                let resp = self.http.get(&url).bearer_auth(&tok).send().await?;
                if resp.status().as_u16() == 404 {
                    break;
                }
                if !resp.status().is_success() {
                    bail!("OneDrive LIST {dir_rel} failed ({})", resp.status());
                }
                let page: GraphChildrenResp = resp.json().await?;
                for item in page.value {
                    let child_rel = if dir_rel.is_empty() {
                        item.name
                    } else {
                        format!("{dir_rel}/{}", item.name)
                    };
                    if item.folder.is_some() {
                        stack.push(child_rel);
                    } else {
                        out.push(child_rel);
                    }
                }
                next_url = page.next_link;
            }
        }
        out.sort();
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_onedrive_paths_cleanly() {
        let store = OneDriveBlobStore::new(OneDriveConfig {
            client_id: "cid".into(),
            client_secret: String::new(),
            refresh_token: "rt".into(),
            root_folder: "/ZaloRust Vault/".into(),
        })
        .expect("store");
        assert_eq!(
            store.item_path_encoded("deltas/17000_5.zrv1"),
            "ZaloRust%20Vault/deltas/17000_5.zrv1"
        );
    }
}
