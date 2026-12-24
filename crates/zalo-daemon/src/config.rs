//! Headless daemon configuration loaded from `{data_dir}/config.toml`
//! with Docker/VPS environment variable overrides.

use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use zalo_sync::{GoogleDriveConfig, OneDriveConfig, S3Config};

use crate::secure_store;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageBackend {
    #[default]
    Local,
    S3,
    OneDrive,
    GoogleDrive,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DaemonConfig {
    pub cache: CacheConfig,
    pub sync: SyncConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CacheConfig {
    pub max_disk_mb: u64,
    pub auto_download_images: bool,
    pub auto_download_max_mb: u64,
    pub thumb_max_px: u32,
    pub thumb_webp_quality: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncConfig {
    pub backend: StorageBackend,
    pub use_s3_sync: bool,
    pub auto_archive_media: bool,
    pub auto_sync_interval_secs: u64,
    pub hot_s3: S3EndpointConfig,
    pub cold_s3: S3EndpointConfig,
    pub onedrive: OAuthCloudConfig,
    pub gdrive: OAuthCloudConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct OAuthCloudConfig {
    pub client_id: String,
    pub client_secret: String,
    pub refresh_token: String,
    pub root_folder: String,
    pub account_label: String,
}

impl Default for OAuthCloudConfig {
    fn default() -> Self {
        Self {
            client_id: String::new(),
            client_secret: String::new(),
            refresh_token: String::new(),
            root_folder: "ZaloRust_E2EE_Vault".into(),
            account_label: String::new(),
        }
    }
}

impl OAuthCloudConfig {
    pub fn to_onedrive_config(&self) -> Option<OneDriveConfig> {
        if self.client_id.trim().is_empty() || self.refresh_token.trim().is_empty() {
            return None;
        }
        Some(OneDriveConfig {
            client_id: self.client_id.trim().to_string(),
            client_secret: self.client_secret.clone(),
            refresh_token: self.refresh_token.clone(),
            root_folder: self.root_folder.trim().to_string(),
        })
    }

    pub fn to_gdrive_config(&self) -> Option<GoogleDriveConfig> {
        if self.client_id.trim().is_empty() || self.refresh_token.trim().is_empty() {
            return None;
        }
        Some(GoogleDriveConfig {
            client_id: self.client_id.trim().to_string(),
            client_secret: self.client_secret.clone(),
            refresh_token: self.refresh_token.clone(),
            root_folder: self.root_folder.trim().to_string(),
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct S3EndpointConfig {
    pub endpoint: String,
    pub bucket: String,
    pub region: String,
    pub access_key_id: String,
    pub secret_access_key: String,
}

impl Default for CacheConfig {
    fn default() -> Self {
        Self {
            max_disk_mb: 1024,
            auto_download_images: true,
            auto_download_max_mb: 25,
            thumb_max_px: 320,
            thumb_webp_quality: 78.0,
        }
    }
}

impl Default for SyncConfig {
    fn default() -> Self {
        Self {
            backend: StorageBackend::Local,
            use_s3_sync: false,
            auto_archive_media: true,
            auto_sync_interval_secs: 30,
            hot_s3: S3EndpointConfig::default(),
            cold_s3: S3EndpointConfig::default(),
            onedrive: OAuthCloudConfig::default(),
            gdrive: OAuthCloudConfig::default(),
        }
    }
}

impl SyncConfig {
    pub fn effective_backend(&self) -> StorageBackend {
        if self.backend == StorageBackend::Local && self.use_s3_sync {
            StorageBackend::S3
        } else {
            self.backend
        }
    }
}

impl Default for S3EndpointConfig {
    fn default() -> Self {
        Self {
            endpoint: String::new(),
            bucket: String::new(),
            region: "auto".into(),
            access_key_id: String::new(),
            secret_access_key: String::new(),
        }
    }
}

impl S3EndpointConfig {
    pub fn to_s3_config(&self) -> Option<S3Config> {
        if self.endpoint.trim().is_empty()
            || self.endpoint.contains("<account_id>")
            || self.bucket.trim().is_empty()
            || self.access_key_id.trim().is_empty()
            || self.secret_access_key.trim().is_empty()
        {
            return None;
        }
        Some(S3Config {
            endpoint: self.endpoint.trim().to_string(),
            bucket: self.bucket.trim().to_string(),
            region: if self.region.trim().is_empty() {
                "auto".into()
            } else {
                self.region.trim().to_string()
            },
            access_key_id: self.access_key_id.trim().to_string(),
            secret_access_key: self.secret_access_key.clone(),
        })
    }
}

impl DaemonConfig {
    pub fn load_with_env(data_dir: &Path) -> Self {
        let mut cfg = match fs::read_to_string(data_dir.join("config.toml")) {
            Ok(raw) => toml::from_str::<Self>(&raw).unwrap_or_default(),
            Err(_) => Self::default(),
        };

        if let Ok(unsealed) = secure_store::unseal_secret_string(&cfg.sync.hot_s3.secret_access_key)
        {
            cfg.sync.hot_s3.secret_access_key = unsealed;
        }
        if let Ok(unsealed) =
            secure_store::unseal_secret_string(&cfg.sync.cold_s3.secret_access_key)
        {
            cfg.sync.cold_s3.secret_access_key = unsealed;
        }
        if let Ok(unsealed) = secure_store::unseal_secret_string(&cfg.sync.onedrive.refresh_token) {
            cfg.sync.onedrive.refresh_token = unsealed;
        }
        if let Ok(unsealed) = secure_store::unseal_secret_string(&cfg.sync.onedrive.client_secret) {
            cfg.sync.onedrive.client_secret = unsealed;
        }
        if let Ok(unsealed) = secure_store::unseal_secret_string(&cfg.sync.gdrive.refresh_token) {
            cfg.sync.gdrive.refresh_token = unsealed;
        }
        if let Ok(unsealed) = secure_store::unseal_secret_string(&cfg.sync.gdrive.client_secret) {
            cfg.sync.gdrive.client_secret = unsealed;
        }

        // Apply Docker/VPS environment variable overrides
        if let Some(v) = env_bool("ZALORUST_USE_S3") {
            cfg.sync.use_s3_sync = v;
            if v {
                cfg.sync.backend = StorageBackend::S3;
            }
        }
        if let Some(b) = env_non_empty("ZALORUST_BACKEND") {
            match b.to_ascii_lowercase().as_str() {
                "s3" => cfg.sync.backend = StorageBackend::S3,
                "onedrive" => cfg.sync.backend = StorageBackend::OneDrive,
                "gdrive" | "google_drive" => cfg.sync.backend = StorageBackend::GoogleDrive,
                "local" => cfg.sync.backend = StorageBackend::Local,
                _ => {}
            }
        }
        if let Some(v) = env_u64("ZALORUST_SYNC_INTERVAL_SECS") {
            cfg.sync.auto_sync_interval_secs = v;
        }
        if let Some(v) = env_u64("ZALORUST_MAX_DISK_MB") {
            cfg.cache.max_disk_mb = v;
        }
        apply_s3_env(&mut cfg.sync.hot_s3, "ZALORUST_HOT_S3_");
        apply_s3_env(&mut cfg.sync.cold_s3, "ZALORUST_COLD_S3_");
        apply_oauth_env(&mut cfg.sync.onedrive, "ZALORUST_ONEDRIVE_");
        apply_oauth_env(&mut cfg.sync.gdrive, "ZALORUST_GDRIVE_");
        cfg
    }

    pub fn max_cache_bytes(&self) -> u64 {
        self.cache.max_disk_mb.max(128) * 1024 * 1024
    }

    pub fn max_download_bytes(&self) -> usize {
        (self.cache.auto_download_max_mb.clamp(1, 200) * 1024 * 1024) as usize
    }
}

fn env_non_empty(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn env_bool(key: &str) -> Option<bool> {
    let raw = env_non_empty(key)?.to_ascii_lowercase();
    match raw.as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn env_u64(key: &str) -> Option<u64> {
    env_non_empty(key)?.parse().ok()
}

fn apply_s3_env(target: &mut S3EndpointConfig, prefix: &str) {
    if let Some(v) = env_non_empty(&format!("{prefix}ENDPOINT")) {
        target.endpoint = v;
    }
    if let Some(v) = env_non_empty(&format!("{prefix}BUCKET")) {
        target.bucket = v;
    }
    if let Some(v) = env_non_empty(&format!("{prefix}REGION")) {
        target.region = v;
    }
    if let Some(v) = env_non_empty(&format!("{prefix}ACCESS_KEY")) {
        target.access_key_id = v;
    }
    if let Some(v) = env_non_empty(&format!("{prefix}SECRET_KEY")) {
        target.secret_access_key = v;
    }
}

fn apply_oauth_env(target: &mut OAuthCloudConfig, prefix: &str) {
    if let Some(v) = env_non_empty(&format!("{prefix}CLIENT_ID")) {
        target.client_id = v;
    }
    if let Some(v) = env_non_empty(&format!("{prefix}CLIENT_SECRET")) {
        target.client_secret = v;
    }
    if let Some(v) = env_non_empty(&format!("{prefix}REFRESH_TOKEN")) {
        target.refresh_token = v;
    }
    if let Some(v) = env_non_empty(&format!("{prefix}ROOT_FOLDER")) {
        target.root_folder = v;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_s3_endpoint_only_when_complete() {
        let mut ep = S3EndpointConfig {
            endpoint: "http://minio:9000".into(),
            bucket: "zalorust-hot".into(),
            region: "us-east-1".into(),
            access_key_id: "key".into(),
            secret_access_key: String::new(),
        };
        assert!(ep.to_s3_config().is_none());
        ep.secret_access_key = "secret".into();
        let cfg = ep.to_s3_config().expect("complete s3 config");
        assert_eq!(cfg.bucket, "zalorust-hot");
    }
}
