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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WallpaperFit {
    /// Fit the entire image inside the panel without cropping, flanked by a soft blurred ambient fill.
    #[default]
    Contain,
    /// Fill the entire panel edge-to-edge, cropping overflow according to `wallpaper_position`.
    Cover,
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

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct QuickReply {
    /// Short trigger keyword without leading `/` (e.g. `stk`, `dc`, `chao`).
    pub shortcut: String,
    /// Brief display label shown in the `/` popup.
    pub title: String,
    /// Full message body inserted into the composer.
    pub content: String,
}

pub fn default_quick_replies() -> Vec<QuickReply> {
    vec![
        QuickReply {
            shortcut: "chao".into(),
            title: "Chào hỏi nhanh".into(),
            content: "Chào bạn, mình có thể hỗ trợ gì cho bạn ạ?".into(),
        },
        QuickReply {
            shortcut: "camon".into(),
            title: "Cảm ơn".into(),
            content: "Cảm ơn bạn nhiều nhé! Cần gì cứ nhắn mình nha.".into(),
        },
        QuickReply {
            shortcut: "ok".into(),
            title: "Xác nhận đã nhận".into(),
            content: "Mình đã nhận thông tin, để mình kiểm tra và phản hồi sớm nhất nhé.".into(),
        },
        QuickReply {
            shortcut: "stk".into(),
            title: "Thông tin chuyển khoản".into(),
            content: "Thông tin chuyển khoản:\n- Ngân hàng: \n- Số TK: \n- Chủ TK: ".into(),
        },
    ]
}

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
    /// Relative filename inside `{data_dir}` for the compressed WebP wallpaper (empty = none).
    pub wallpaper_file: String,
    /// Render the custom blurred wallpaper behind the Dashboard view.
    pub wallpaper_on_dashboard: bool,
    /// Render the custom blurred wallpaper behind the Chat canvas.
    pub wallpaper_on_chat: bool,
    /// How the wallpaper fits the viewport (`contain` = full uncropped photo + ambient blur, `cover` = edge-to-edge).
    pub wallpaper_fit: WallpaperFit,
    /// Framing alignment (`0.0` = top/left, `0.5` = center, `1.0` = bottom/right).
    pub wallpaper_position: f32,
    /// Soft blur sigma baked once into the GPU texture (0.0 = sharp .. 12.0 = dreamy).
    pub wallpaper_blur: f32,
    /// Visibility/intensity of the wallpaper behind the theme-matched veil (0.10..=0.90).
    pub wallpaper_opacity: f32,
    /// Frosted glass opacity of Dashboard cards when Dashboard wallpaper is active (0.25..=0.95).
    pub wallpaper_card_alpha: f32,
    #[serde(default = "default_quick_replies")]
    pub quick_replies: Vec<QuickReply>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncConfig {
    pub backend: StorageBackend,
    pub use_s3_sync: bool,
    pub auto_archive_media: bool,
    pub auto_sync_interval_secs: u64,
    /// Automatically unlock the E2EE Vault at startup using the DPAPI-sealed passphrase below.
    pub auto_unlock_vault: bool,
    /// E2EE Vault passphrase (always sealed via Windows DPAPI `dpapi:...` before hitting disk).
    pub saved_vault_passphrase: String,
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
            wallpaper_file: String::new(),
            wallpaper_on_dashboard: true,
            wallpaper_on_chat: true,
            wallpaper_fit: WallpaperFit::Contain,
            wallpaper_position: 0.5,
            wallpaper_blur: 3.0,
            wallpaper_opacity: 0.40,
            wallpaper_card_alpha: 0.58,
            quick_replies: default_quick_replies(),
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
            auto_unlock_vault: true,
            saved_vault_passphrase: String::new(),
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
        if let Ok(unsealed) =
            secure_store::unseal_secret_string(&cfg.sync.saved_vault_passphrase)
        {
            cfg.sync.saved_vault_passphrase = unsealed;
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
        to_write.sync.saved_vault_passphrase =
            secure_store::seal_secret_string(&to_write.sync.saved_vault_passphrase)?;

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
        cfg.sync.saved_vault_passphrase = "MY_E2EE_MASTER_PASS".into();
        cfg.desktop.quick_replies.push(QuickReply {
            shortcut: "dc".into(),
            title: "Địa chỉ kho".into(),
            content: "123 Đường ABC, TP.HCM".into(),
        });

        cfg.save_to_dir(&dir).expect("save config");
        let on_disk = fs::read_to_string(AppConfig::path_in(&dir)).expect("read toml");

        #[cfg(target_os = "windows")]
        {
            assert!(!on_disk.contains("SUPER_SECRET_R2_KEY"));
            assert!(!on_disk.contains("SUPER_SECRET_MINIO_KEY"));
            assert!(!on_disk.contains("ONEDRIVE_REFRESH_SECRET"));
            assert!(!on_disk.contains("GDRIVE_REFRESH_SECRET"));
            assert!(!on_disk.contains("GDRIVE_CLIENT_SECRET"));
            assert!(!on_disk.contains("MY_E2EE_MASTER_PASS"));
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
        assert_eq!(loaded.sync.saved_vault_passphrase, "MY_E2EE_MASTER_PASS");
        assert!(loaded.desktop.quick_replies.iter().any(|q| q.shortcut == "dc"));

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
        assert!(parsed.desktop.wallpaper_file.is_empty());
        assert!(parsed.desktop.wallpaper_on_dashboard);
        assert!(parsed.desktop.wallpaper_on_chat);
        assert_eq!(parsed.desktop.wallpaper_fit, WallpaperFit::Contain);
        assert!((parsed.desktop.wallpaper_position - 0.5).abs() < 0.01);
        assert!((parsed.desktop.wallpaper_blur - 3.0).abs() < 0.01);
        assert!((parsed.desktop.wallpaper_opacity - 0.40).abs() < 0.01);
        assert!((parsed.desktop.wallpaper_card_alpha - 0.58).abs() < 0.01);
        assert!(parsed.desktop.dark_mode);
        assert!(!parsed.desktop.quick_replies.is_empty());
        assert!(parsed.sync.auto_unlock_vault);
        assert!(parsed.sync.saved_vault_passphrase.is_empty());
    }
}
