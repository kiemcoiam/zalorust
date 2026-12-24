//! Safe SHA-256 verified Auto-Updater for ZaloRust Desktop.
//!
//! Supports:
//! - GitHub Releases API (`https://api.github.com/repos/<owner>/<repo>/releases/latest`)
//!   with mandatory `SHA256SUMS.txt` verification
//! - Self-hosted JSON manifest:
//!   `{ "version": "0.2.0", "download_url": "https://...", "sha256": "<64-hex>", "notes": "..." }`
//!
//! Never executes any downloaded installer unless its SHA-256 matches exactly.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use serde::Deserialize;
use sha2::{Digest, Sha256};

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const MAX_INSTALLER_BYTES: usize = 200 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct UpdateInfo {
    pub version: String,
    pub download_url: String,
    pub expected_sha256: String,
    pub asset_name: String,
    pub notes: String,
}

#[derive(Debug, Deserialize)]
struct CustomManifest {
    version: String,
    download_url: String,
    sha256: String,
    #[serde(default)]
    asset_name: Option<String>,
    #[serde(default)]
    notes: String,
}

#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

#[derive(Debug, Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
}

/// Compare two semantic version strings (ignoring leading `v`/`V` and optional pre-release suffix).
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    let cur = parse_semver_tuple(current);
    let cand = parse_semver_tuple(candidate);
    cand > cur
}

fn parse_semver_tuple(v: &str) -> (u64, u64, u64) {
    let trimmed = v.trim().trim_start_matches(['v', 'V']);
    let core = trimmed.split(['-', '+']).next().unwrap_or(trimmed);
    let mut parts = core.split('.');
    let major = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let minor = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let patch = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    (major, minor, patch)
}

/// Parse a `SHA256SUMS.txt` file (`<64-hex>  <filename>`) and return the expected hash for `asset_name`.
pub fn parse_sha256_for_asset(sums_text: &str, asset_name: &str) -> Option<String> {
    let target = asset_name.trim().to_ascii_lowercase();
    for line in sums_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let hash = parts.next()?;
        let name = parts.next()?.trim_start_matches('*').trim_start_matches("./");
        if hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
            && name.to_ascii_lowercase() == target
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

/// Check either a custom JSON manifest URL or a GitHub Releases API `/releases/latest` URL.
pub async fn check_for_update(manifest_url: &str) -> Result<Option<UpdateInfo>> {
    let url = manifest_url.trim();
    if url.is_empty() {
        bail!("Chưa cấu hình URL kiểm tra cập nhật trong Cài đặt.");
    }
    if !url.starts_with("https://") && !url.starts_with("http://127.0.0.1") {
        bail!("URL cập nhật bắt buộc dùng HTTPS để chống giả mạo.");
    }

    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .user_agent(format!("ZaloRust/{CURRENT_VERSION}"))
        .build()?;

    let resp = http.get(url).send().await?;
    if !resp.status().is_success() {
        bail!("Máy chủ cập nhật trả về HTTP {}", resp.status());
    }
    let body = resp.text().await?;

    // Format 1: Custom JSON manifest
    if let Ok(custom) = serde_json::from_str::<CustomManifest>(&body) {
        validate_sha256_hex(&custom.sha256)?;
        if !is_newer_version(CURRENT_VERSION, &custom.version) {
            return Ok(None);
        }
        let asset_name = custom.asset_name.unwrap_or_else(|| {
            custom
                .download_url
                .rsplit('/')
                .next()
                .filter(|s| !s.is_empty())
                .unwrap_or("ZaloRust-Setup.exe")
                .to_string()
        });
        return Ok(Some(UpdateInfo {
            version: custom.version.trim_start_matches(['v', 'V']).to_string(),
            download_url: custom.download_url,
            expected_sha256: custom.sha256.trim().to_ascii_lowercase(),
            asset_name,
            notes: custom.notes,
        }));
    }

    // Format 2: GitHub Releases API JSON
    let gh: GithubRelease = serde_json::from_str(&body)
        .map_err(|e| anyhow!("Không phân tích được JSON cập nhật: {e}"))?;
    if !is_newer_version(CURRENT_VERSION, &gh.tag_name) {
        return Ok(None);
    }

    let installer_asset = gh
        .assets
        .iter()
        .find(|a| {
            let low = a.name.to_ascii_lowercase();
            low.contains("setup") && low.ends_with(".exe")
        })
        .ok_or_else(|| anyhow!("Bản phát hành {} không có tệp cài đặt Windows (.exe).", gh.tag_name))?;

    let sums_asset = gh
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("SHA256SUMS.txt"))
        .ok_or_else(|| {
            anyhow!(
                "Bản phát hành {} thiếu tệp SHA256SUMS.txt — từ chối cập nhật không có chữ ký băm.",
                gh.tag_name
            )
        })?;

    let sums_resp = http.get(&sums_asset.browser_download_url).send().await?;
    if !sums_resp.status().is_success() {
        bail!("Không tải được SHA256SUMS.txt (HTTP {})", sums_resp.status());
    }
    let sums_text = sums_resp.text().await?;
    let expected_sha256 = parse_sha256_for_asset(&sums_text, &installer_asset.name).ok_or_else(
        || {
            anyhow!(
                "Không tìm thấy mã SHA-256 cho '{}' trong SHA256SUMS.txt.",
                installer_asset.name
            )
        },
    )?;

    Ok(Some(UpdateInfo {
        version: gh.tag_name.trim_start_matches(['v', 'V']).to_string(),
        download_url: installer_asset.browser_download_url.clone(),
        expected_sha256,
        asset_name: installer_asset.name.clone(),
        notes: gh.body,
    }))
}

/// Download installer into `dest_dir`, verify its SHA-256 hash strictly, and return verified path.
pub async fn download_and_verify_update(info: &UpdateInfo, dest_dir: &Path) -> Result<PathBuf> {
    validate_sha256_hex(&info.expected_sha256)?;
    if !info.download_url.starts_with("https://")
        && !info.download_url.starts_with("http://127.0.0.1")
    {
        bail!("Link tải gói cập nhật phải dùng HTTPS.");
    }

    tokio::fs::create_dir_all(dest_dir).await?;
    let safe_name: String = info
        .asset_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let final_path = dest_dir.join(&safe_name);
    let part_path = dest_dir.join(format!("{safe_name}.part"));

    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(300))
        .user_agent(format!("ZaloRust/{CURRENT_VERSION}"))
        .build()?;

    let resp = http.get(&info.download_url).send().await?;
    if !resp.status().is_success() {
        bail!("Tải bản cập nhật thất bại (HTTP {})", resp.status());
    }
    let bytes = resp.bytes().await?;
    if bytes.is_empty() || bytes.len() > MAX_INSTALLER_BYTES {
        bail!(
            "Kích thước gói cập nhật bất thường ({} bytes) — hủy cài đặt.",
            bytes.len()
        );
    }

    tokio::fs::write(&part_path, &bytes).await?;
    if let Err(e) = verify_bytes_sha256(&bytes, &info.expected_sha256) {
        let _ = tokio::fs::remove_file(&part_path).await;
        return Err(e);
    }

    if final_path.exists() {
        let _ = tokio::fs::remove_file(&final_path).await;
    }
    tokio::fs::rename(&part_path, &final_path).await?;
    Ok(final_path)
}

pub fn verify_bytes_sha256(bytes: &[u8], expected_hex: &str) -> Result<()> {
    validate_sha256_hex(expected_hex)?;
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let actual = hex::encode(hasher.finalize());
    let expected = expected_hex.trim().to_ascii_lowercase();
    if actual != expected {
        bail!(
            "Xác thực SHA-256 thất bại! Kỳ vọng {}, thực tế {}. Đã xóa tệp tải về để bảo vệ máy.",
            expected,
            actual
        );
    }
    Ok(())
}

fn validate_sha256_hex(s: &str) -> Result<()> {
    let trimmed = s.trim();
    if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("Mã SHA-256 không hợp lệ (phải đúng 64 ký tự hex).");
    }
    Ok(())
}

/// Launch the verified Inno Setup installer in silent auto-restart mode.
pub fn launch_silent_installer(installer_path: &Path) -> Result<()> {
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new(installer_path)
            .args(["/SILENT", "/CLOSEAPPLICATIONS", "/RESTARTAPPLICATIONS"])
            .spawn()?;
        Ok(())
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = installer_path;
        bail!("Cài đặt tự động chỉ hỗ trợ trên Windows.");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_semver_versions_accurately() {
        assert!(is_newer_version("0.1.0", "0.2.0"));
        assert!(is_newer_version("0.1.0", "v0.1.1"));
        assert!(is_newer_version("0.9.9", "1.0.0"));
        assert!(!is_newer_version("0.2.0", "0.2.0"));
        assert!(!is_newer_version("0.2.0", "0.1.9"));
        assert!(!is_newer_version("1.0.0", "v0.9.99"));
    }

    #[test]
    fn parses_sha256sums_and_rejects_tampered_payload() {
        let payload = b"ZaloRust verified installer binary bytes";
        let mut h = Sha256::new();
        h.update(payload);
        let good_hash = hex::encode(h.finalize());

        let sums = format!(
            "# release sums\n{good_hash}  ZaloRust-Setup-0.2.0-x86_64.exe\n0000000000000000000000000000000000000000000000000000000000000000  other.zip\n"
        );
        let parsed = parse_sha256_for_asset(&sums, "ZaloRust-Setup-0.2.0-x86_64.exe")
            .expect("found hash");
        assert_eq!(parsed, good_hash);
        assert!(parse_sha256_for_asset(&sums, "missing.exe").is_none());

        verify_bytes_sha256(payload, &parsed).expect("valid sha256");
        assert!(verify_bytes_sha256(b"tampered bytes!", &parsed).is_err());
    }
}
