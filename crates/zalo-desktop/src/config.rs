//! Persistent desktop & archiver configuration stored at `{data_dir}/config.toml`.
//!
//! Any S3 `secret_access_key` is automatically sealed with Windows DPAPI before
//! hitting disk so no credentials are ever stored in plain text.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;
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
pub struct AppConfig {
    pub cache: CacheConfig,
    pub desktop: DesktopConfig,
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

pub const DEFAULT_UPDATE_MANIFEST_URL: &str =
    match option_env!("ZALORUST_UPDATE_URL") {
        Some(url) => url,
        None => "https://api.github.com/repos/kiemcoiam/zalorust/releases/latest",
    };

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DesktopConfig {
    pub close_to_tray: bool,
    pub enable_toast: bool,
    pub toast_hide_preview: bool,
    pub dark_mode: bool,
    pub theme_id: String,
    pub accent_override: String,
    pub personal_tagline: String,
    pub font_scale: f32,
    pub auto_check_updates: bool,
    pub auto_install_updates: bool,
    pub update_manifest_url: String,
    pub start_on_dashboard: bool,
    pub compact_mode: bool,
    pub sidebar_collapsed: bool,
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
    pub fn is_connected(&self) -> bool {
        !self.client_id.trim().is_empty() && !self.refresh_token.trim().is_empty()
    }

    pub fn to_onedrive_config(&self) -> Option<OneDriveConfig> {
        if !self.is_connected() {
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
        if !self.is_connected() {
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
            max_disk_mb: 2048,
            auto_download_images: true,
            auto_download_max_mb: 15,
            thumb_max_px: 320,
            thumb_webp_quality: 78.0,
        }
    }
}

impl Default for DesktopConfig {
    fn default() -> Self {
        Self {
            close_to_tray: true,
            enable_toast: true,
            toast_hide_preview: false,
            dark_mode: false,
            theme_id: "zalobt_signature".into(),
            accent_override: String::new(),
            personal_tagline: "ZaloBT • Bản cá nhân siêu nhẹ & riêng tư".into(),
            font_scale: 1.0,
            auto_check_updates: true,
            auto_install_updates: true,
            update_manifest_url: DEFAULT_UPDATE_MANIFEST_URL.into(),
            start_on_dashboard: true,
            compact_mode: false,
            sidebar_collapsed: false,
        }
    }
}

impl Default for SyncConfig {
    fn default() -> Self {
        let mut onedrive = OAuthCloudConfig::default();
        if let Some(cid) = option_env!("ZALORUST_ONEDRIVE_CLIENT_ID") {
            onedrive.client_id = cid.to_string();
        }
        let mut gdrive = OAuthCloudConfig::default();
        if let Some(cid) = option_env!("ZALORUST_GDRIVE_CLIENT_ID") {
            gdrive.client_id = cid.to_string();
        }
        if let Some(sec) = option_env!("ZALORUST_GDRIVE_CLIENT_SECRET") {
            gdrive.client_secret = sec.to_string();
        }
        Self {
            backend: StorageBackend::Local,
            use_s3_sync: false,
            auto_archive_media: true,
            auto_sync_interval_secs: 45,
            hot_s3: S3EndpointConfig {
                endpoint: "https://<account_id>.r2.cloudflarestorage.com".into(),
                bucket: "zalorust-hot".into(),
                region: "auto".into(),
                access_key_id: String::new(),
                secret_access_key: String::new(),
            },
            cold_s3: S3EndpointConfig {
                endpoint: "https://s3.your-vps.com".into(),
                bucket: "zalorust-media".into(),
                region: "us-east-1".into(),
                access_key_id: String::new(),
                secret_access_key: String::new(),
            },
            onedrive,
            gdrive,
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

impl AppConfig {
    pub fn path_in(data_dir: &Path) -> PathBuf {
        data_dir.join("config.toml")
    }

    pub fn load_from_dir(data_dir: &Path) -> Self {
        let path = Self::path_in(data_dir);
        let Ok(raw) = fs::read_to_string(&path) else {
            return Self::default();
        };
        let mut cfg: Self = toml::from_str(&raw).unwrap_or_default();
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
        if cfg.sync.backend == StorageBackend::Local && cfg.sync.use_s3_sync {
            cfg.sync.backend = StorageBackend::S3;
        }
        if cfg.desktop.update_manifest_url.trim().is_empty() {
            cfg.desktop.update_manifest_url = DEFAULT_UPDATE_MANIFEST_URL.into();
        }
        cfg
    }

    pub fn save_to_dir(&self, data_dir: &Path) -> Result<()> {
        fs::create_dir_all(data_dir)?;
        let mut to_write = self.clone();
        to_write.sync.use_s3_sync = to_write.sync.backend == StorageBackend::S3;
        to_write.sync.hot_s3.secret_access_key =
            secure_store::seal_secret_string(&to_write.sync.hot_s3.secret_access_key)?;
        to_write.sync.cold_s3.secret_access_key =
            secure_store::seal_secret_string(&to_write.sync.cold_s3.secret_access_key)?;
        to_write.sync.onedrive.refresh_token =
            secure_store::seal_secret_string(&to_write.sync.onedrive.refresh_token)?;
        to_write.sync.onedrive.client_secret =
            secure_store::seal_secret_string(&to_write.sync.onedrive.client_secret)?;
        to_write.sync.gdrive.refresh_token =
            secure_store::seal_secret_string(&to_write.sync.gdrive.refresh_token)?;
        to_write.sync.gdrive.client_secret =
            secure_store::seal_secret_string(&to_write.sync.gdrive.client_secret)?;

        let serialized = toml::to_string_pretty(&to_write)?;
        let path = Self::path_in(data_dir);
        let tmp = data_dir.join("config.toml.tmp");
        fs::write(&tmp, serialized)?;
        fs::rename(&tmp, &path)?;
        Ok(())
    }

    pub fn max_cache_bytes(&self) -> u64 {
        self.cache.max_disk_mb.max(128) * 1024 * 1024
    }

    pub fn max_download_bytes(&self) -> usize {
        (self.cache.auto_download_max_mb.clamp(1, 200) * 1024 * 1024) as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_toml_roundtrip_seals_s3_secrets() {
        let dir = std::env::temp_dir().join(format!("zalorust_cfg_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);

        let mut cfg = AppConfig::default();
        cfg.cache.max_disk_mb = 1024;
        cfg.desktop.close_to_tray = false;
        cfg.sync.use_s3_sync = true;
        cfg.sync.hot_s3.secret_access_key = "SUPER_SECRET_R2_KEY".into();
        cfg.sync.cold_s3.secret_access_key = "SUPER_SECRET_MINIO_KEY".into();
        cfg.sync.onedrive.refresh_token = "ONEDRIVE_REFRESH_SECRET".into();
        cfg.sync.gdrive.refresh_token = "GDRIVE_REFRESH_SECRET".into();
        cfg.sync.gdrive.client_secret = "GDRIVE_CLIENT_SECRET".into();

        cfg.save_to_dir(&dir).expect("save config");
        let on_disk = fs::read_to_string(AppConfig::path_in(&dir)).expect("read toml");

        #[cfg(target_os = "windows")]
        {
            assert!(!on_disk.contains("SUPER_SECRET_R2_KEY"));
            assert!(!on_disk.contains("SUPER_SECRET_MINIO_KEY"));
            assert!(!on_disk.contains("ONEDRIVE_REFRESH_SECRET"));
            assert!(!on_disk.contains("GDRIVE_REFRESH_SECRET"));
            assert!(!on_disk.contains("GDRIVE_CLIENT_SECRET"));
            assert!(on_disk.contains("dpapi:"));
        }

        let loaded = AppConfig::load_from_dir(&dir);
        assert_eq!(loaded.cache.max_disk_mb, 1024);
        assert!(!loaded.desktop.close_to_tray);
        assert_eq!(loaded.sync.hot_s3.secret_access_key, "SUPER_SECRET_R2_KEY");
        assert_eq!(
            loaded.sync.cold_s3.secret_access_key,
            "SUPER_SECRET_MINIO_KEY"
        );
        assert_eq!(loaded.sync.onedrive.refresh_token, "ONEDRIVE_REFRESH_SECRET");
        assert_eq!(loaded.sync.gdrive.refresh_token, "GDRIVE_REFRESH_SECRET");
        assert_eq!(loaded.sync.gdrive.client_secret, "GDRIVE_CLIENT_SECRET");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_config_without_new_desktop_fields_uses_defaults() {
        let legacy_toml = r#"
[desktop]
close_to_tray = true
dark_mode = true
"#;
        let parsed: AppConfig = toml::from_str(legacy_toml).expect("parse legacy toml");
        assert!(parsed.desktop.start_on_dashboard);
        assert!(!parsed.desktop.compact_mode);
        assert!(!parsed.desktop.sidebar_collapsed);
        assert!(parsed.desktop.dark_mode);
    }
}
