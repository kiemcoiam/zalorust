//! Pure-Rust Google Drive API v3 `BlobStore` backend.
//!
//! Uses least-privilege `drive.file` scope (only accesses files/folders created by ZaloRust).
//! Works with Google Drive Personal & Google Workspace 5TB accounts!
//! - Caches folder path -> Drive folder ID in memory to minimize API calls.
//! - Uses resumable uploads for blobs > 4 MiB and multipart upload for smaller blobs.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use chrono::Utc;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

use crate::blob_store::BlobStore;
use crate::oauth::{refresh_access_token, url_encode, OAuthProvider};

const DRIVE_API: &str = "https://www.googleapis.com/drive/v3";
const DRIVE_UPLOAD_API: &str = "https://www.googleapis.com/upload/drive/v3";
const FOLDER_MIME: &str = "application/vnd.google-apps.folder";
const MULTIPART_UPLOAD_LIMIT: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoogleDriveConfig {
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
pub struct GoogleDriveBlobStore {
    cfg: GoogleDriveConfig,
    http: Client,
    token: Arc<RwLock<TokenState>>,
    folder_cache: Arc<RwLock<HashMap<String, String>>>,
}

#[derive(Debug, Deserialize)]
struct DriveFileList {
    #[serde(default)]
    files: Vec<DriveFileItem>,
    #[serde(rename = "nextPageToken")]
    next_page_token: Option<String>,
}

#[derive(Debug, Deserialize)]
struct DriveFileItem {
    id: String,
    name: String,
    #[serde(rename = "mimeType", default)]
    mime_type: String,
}

impl GoogleDriveBlobStore {
    pub fn new(cfg: GoogleDriveConfig) -> Result<Self> {
        if cfg.client_id.trim().is_empty() || cfg.refresh_token.trim().is_empty() {
            bail!("Thiếu Client ID hoặc Refresh Token cho Google Drive.");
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
            folder_cache: Arc::new(RwLock::new(HashMap::new())),
        })
    }

    pub async fn latest_refresh_token(&self) -> String {
        self.token.read().await.refresh_token.clone()
    }

    /// Verify Google Drive connectivity and return `(email_or_name, limit_bytes, usage_bytes)`.
    pub async fn probe_drive_quota(&self) -> Result<(String, u64, u64)> {
        let tok = self.valid_access_token().await?;
        let resp = self
            .http
            .get(format!("{DRIVE_API}/about?fields=user,storageQuota"))
            .bearer_auth(&tok)
            .send()
            .await?;
        if !resp.status().is_success() {
            let st = resp.status();
            let txt = resp.text().await.unwrap_or_default();
            bail!("Kiểm tra Google Drive thất bại ({st}): {txt}");
        }
        let json: serde_json::Value = resp.json().await?;
        let user = json["user"]["emailAddress"]
            .as_str()
            .or_else(|| json["user"]["displayName"].as_str())
            .unwrap_or("Google Drive")
            .to_string();
        let limit = json["storageQuota"]["limit"]
            .as_str()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        let usage = json["storageQuota"]["usage"]
            .as_str()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        Ok((user, limit, usage))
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
            OAuthProvider::GoogleDrive,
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

    fn root_name(&self) -> &str {
        let r = self.cfg.root_folder.trim().trim_matches('/');
        if r.is_empty() {
            "ZaloRust_E2EE_Vault"
        } else {
            r
        }
    }

    async fn find_child_id(
        &self,
        tok: &str,
        parent_id: &str,
        name: &str,
        only_folder: bool,
    ) -> Result<Option<String>> {
        let escaped = escape_drive_query(name);
        let mime_clause = if only_folder {
            format!(" and mimeType = '{FOLDER_MIME}'")
        } else {
            String::new()
        };
        let q = format!(
            "'{parent_id}' in parents and name = '{escaped}' and trashed = false{mime_clause}"
        );
        let url = format!(
            "{DRIVE_API}/files?q={}&fields=files(id,name,mimeType)&pageSize=1",
            url_encode(&q)
        );
        let resp = self.http.get(&url).bearer_auth(tok).send().await?;
        if !resp.status().is_success() {
            let st = resp.status();
            let txt = resp.text().await.unwrap_or_default();
            bail!("Google Drive find child '{name}' failed ({st}): {txt}");
        }
        let list: DriveFileList = resp.json().await?;
        Ok(list.files.into_iter().next().map(|f| f.id))
    }

    async fn create_folder(&self, tok: &str, parent_id: &str, name: &str) -> Result<String> {
        let resp = self
            .http
            .post(format!("{DRIVE_API}/files?fields=id"))
            .bearer_auth(tok)
            .json(&serde_json::json!({
                "name": name,
                "mimeType": FOLDER_MIME,
                "parents": [parent_id]
            }))
            .send()
            .await?;
        if !resp.status().is_success() {
            let st = resp.status();
            let txt = resp.text().await.unwrap_or_default();
            bail!("Google Drive create folder '{name}' failed ({st}): {txt}");
        }
        let json: serde_json::Value = resp.json().await?;
        json["id"]
            .as_str()
            .map(String::from)
            .ok_or_else(|| anyhow!("Google Drive create folder returned no id"))
    }

    async fn resolve_folder_path(
        &self,
        tok: &str,
        rel_dir: &str,
        create_missing: bool,
    ) -> Result<Option<String>> {
        let clean = rel_dir.trim_matches('/');
        let full_path = if clean.is_empty() {
            self.root_name().to_string()
        } else {
            format!("{}/{clean}", self.root_name())
        };

        if let Some(cached) = self.folder_cache.read().await.get(&full_path).cloned() {
            return Ok(Some(cached));
        }

        let mut current_parent = "root".to_string();
        let mut built = String::new();
        for seg in full_path.split('/').filter(|s| !s.is_empty()) {
            if !built.is_empty() {
                built.push('/');
            }
            built.push_str(seg);

            if let Some(cached) = self.folder_cache.read().await.get(&built).cloned() {
                current_parent = cached;
                continue;
            }

            let found = self
                .find_child_id(tok, &current_parent, seg, true)
                .await?;
            let next_id = match found {
                Some(id) => id,
                None if create_missing => self.create_folder(tok, &current_parent, seg).await?,
                None => return Ok(None),
            };
            self.folder_cache
                .write()
                .await
                .insert(built.clone(), next_id.clone());
            current_parent = next_id;
        }
        Ok(Some(current_parent))
    }

    async fn upload_resumable(
        &self,
        tok: &str,
        parent_id: &str,
        filename: &str,
        existing_id: Option<&str>,
        data: &[u8],
    ) -> Result<()> {
        let init_resp = if let Some(fid) = existing_id {
            self.http
                .patch(format!(
                    "{DRIVE_UPLOAD_API}/files/{fid}?uploadType=resumable"
                ))
                .bearer_auth(tok)
                .header("X-Upload-Content-Type", "application/octet-stream")
                .header("X-Upload-Content-Length", data.len().to_string())
                .send()
                .await?
        } else {
            self.http
                .post(format!("{DRIVE_UPLOAD_API}/files?uploadType=resumable"))
                .bearer_auth(tok)
                .header("X-Upload-Content-Type", "application/octet-stream")
                .header("X-Upload-Content-Length", data.len().to_string())
                .json(&serde_json::json!({
                    "name": filename,
                    "parents": [parent_id]
                }))
                .send()
                .await?
        };
        if !init_resp.status().is_success() {
            let st = init_resp.status();
            let txt = init_resp.text().await.unwrap_or_default();
            bail!("Google Drive resumable init failed ({st}): {txt}");
        }
        let upload_url = init_resp
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| anyhow!("Google Drive resumable upload returned no Location header"))?
            .to_string();

        let put_resp = self
            .http
            .put(&upload_url)
            .header("Content-Type", "application/octet-stream")
            .body(data.to_vec())
            .send()
            .await?;
        if !put_resp.status().is_success() {
            let st = put_resp.status();
            let txt = put_resp.text().await.unwrap_or_default();
            bail!("Google Drive resumable PUT failed ({st}): {txt}");
        }
        Ok(())
    }
}

impl BlobStore for GoogleDriveBlobStore {
    async fn put(&self, key: &str, data: &[u8]) -> Result<()> {
        let tok = self.valid_access_token().await?;
        let (dir_rel, filename) = split_key_dir_and_name(key);
        let parent_id = self
            .resolve_folder_path(&tok, dir_rel, true)
            .await?
            .ok_or_else(|| anyhow!("Không tạo được thư mục Google Drive cho {key}"))?;

        let existing_id = self.find_child_id(&tok, &parent_id, filename, false).await?;

        if data.len() > MULTIPART_UPLOAD_LIMIT {
            return self
                .upload_resumable(&tok, &parent_id, filename, existing_id.as_deref(), data)
                .await;
        }

        if let Some(fid) = existing_id {
            let resp = self
                .http
                .patch(format!("{DRIVE_UPLOAD_API}/files/{fid}?uploadType=media"))
                .bearer_auth(&tok)
                .header("Content-Type", "application/octet-stream")
                .body(data.to_vec())
                .send()
                .await?;
            if !resp.status().is_success() {
                let st = resp.status();
                let txt = resp.text().await.unwrap_or_default();
                bail!("Google Drive PATCH {key} failed ({st}): {txt}");
            }
            return Ok(());
        }

        let boundary = "ZaloRustGDriveBoundary7f2a";
        let meta = serde_json::json!({
            "name": filename,
            "parents": [parent_id]
        })
        .to_string();
        let mut body = Vec::with_capacity(meta.len() + data.len() + 256);
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n{meta}\r\n--{boundary}\r\nContent-Type: application/octet-stream\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(data);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

        let resp = self
            .http
            .post(format!("{DRIVE_UPLOAD_API}/files?uploadType=multipart"))
            .bearer_auth(&tok)
            .header(
                "Content-Type",
                format!("multipart/related; boundary={boundary}"),
            )
            .body(body)
            .send()
            .await?;
        if !resp.status().is_success() {
            let st = resp.status();
            let txt = resp.text().await.unwrap_or_default();
            bail!("Google Drive upload {key} failed ({st}): {txt}");
        }
        Ok(())
    }

    async fn get(&self, key: &str) -> Result<Option<Vec<u8>>> {
        let tok = self.valid_access_token().await?;
        let (dir_rel, filename) = split_key_dir_and_name(key);
        let Some(parent_id) = self.resolve_folder_path(&tok, dir_rel, false).await? else {
            return Ok(None);
        };
        let Some(fid) = self.find_child_id(&tok, &parent_id, filename, false).await? else {
            return Ok(None);
        };
        let resp = self
            .http
            .get(format!("{DRIVE_API}/files/{fid}?alt=media"))
            .bearer_auth(&tok)
            .send()
            .await?;
        if resp.status().as_u16() == 404 {
            return Ok(None);
        }
        if !resp.status().is_success() {
            bail!("Google Drive GET {key} failed ({})", resp.status());
        }
        Ok(Some(resp.bytes().await?.to_vec()))
    }

    async fn exists(&self, key: &str) -> Result<bool> {
        let tok = self.valid_access_token().await?;
        let (dir_rel, filename) = split_key_dir_and_name(key);
        let Some(parent_id) = self.resolve_folder_path(&tok, dir_rel, false).await? else {
            return Ok(false);
        };
        Ok(self
            .find_child_id(&tok, &parent_id, filename, false)
            .await?
            .is_some())
    }

    async fn list_prefix(&self, prefix: &str) -> Result<Vec<String>> {
        let tok = self.valid_access_token().await?;
        let clean_prefix = prefix.trim_matches('/');
        let Some(start_id) = self.resolve_folder_path(&tok, clean_prefix, false).await? else {
            return Ok(Vec::new());
        };

        let mut out = Vec::new();
        let mut stack = vec![(start_id, clean_prefix.to_string())];

        while let Some((folder_id, dir_rel)) = stack.pop() {
            let mut page_token: Option<String> = None;
            loop {
                let q = format!("'{folder_id}' in parents and trashed = false");
                let mut url = format!(
                    "{DRIVE_API}/files?q={}&fields=nextPageToken,files(id,name,mimeType)&pageSize=1000",
                    url_encode(&q)
                );
                if let Some(ref pt) = page_token {
                    url.push_str("&pageToken=");
                    url.push_str(&url_encode(pt));
                }
                let resp = self.http.get(&url).bearer_auth(&tok).send().await?;
                if !resp.status().is_success() {
                    bail!("Google Drive LIST {dir_rel} failed ({})", resp.status());
                }
                let list: DriveFileList = resp.json().await?;
                for f in list.files {
                    let child_rel = if dir_rel.is_empty() {
                        f.name
                    } else {
                        format!("{dir_rel}/{}", f.name)
                    };
                    if f.mime_type == FOLDER_MIME {
                        stack.push((f.id, child_rel));
                    } else {
                        out.push(child_rel);
                    }
                }
                if list.next_page_token.is_none() {
                    break;
                }
                page_token = list.next_page_token;
            }
        }
        out.sort();
        Ok(out)
    }
}

fn split_key_dir_and_name(key: &str) -> (&str, &str) {
    let trimmed = key.trim_matches('/');
    match trimmed.rsplit_once('/') {
        Some((dir, name)) => (dir, name),
        None => ("", trimmed),
    }
}

fn escape_drive_query(input: &str) -> String {
    input.replace('\\', "\\\\").replace('\'', "\\'")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_drive_keys_and_escapes_queries() {
        assert_eq!(
            split_key_dir_and_name("media/ab/deadbeef.zrv1"),
            ("media/ab", "deadbeef.zrv1")
        );
        assert_eq!(split_key_dir_and_name("rootfile.zrv1"), ("", "rootfile.zrv1"));
        assert_eq!(escape_drive_query("a'b\\c"), "a\\'b\\\\c");
    }
}
