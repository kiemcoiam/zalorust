//! Resumable, deduplicating 2-tier E2EE importer for legacy 50-60GB ZaloPC media folders.
//!
//! Features:
//! - Deterministic file walk with SQLite resume checkpoints (`import_checkpoints`)
//! - BLAKE3 content deduplication (skips already-uploaded or forwarded duplicates)
//! - Two-tier E2EE archival: Hot WebP thumbnails (`thumbs/`) + Cold original/WebP blobs (`media/`)
//! - Optional lossless/lossy WebP re-encoding of bulky legacy JPEG/PNG photos (only used when smaller)

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::Result;
use chrono::Utc;
use zalo_store::{convert_image_to_webp, generate_webp_thumbnail, MediaBlobMeta, MessageStore};

use crate::blob_store::BlobStore;
use crate::e2ee::VaultKey;

#[derive(Debug, Clone)]
pub struct ImportOptions {
    pub resume: bool,
    pub generate_hot_thumbs: bool,
    pub thumb_max_px: u32,
    pub thumb_webp_quality: f32,
    pub compress_images_to_webp: bool,
    pub webp_quality: f32,
    pub max_file_bytes: u64,
}

impl Default for ImportOptions {
    fn default() -> Self {
        Self {
            resume: true,
            generate_hot_thumbs: true,
            thumb_max_px: 320,
            thumb_webp_quality: 78.0,
            compress_images_to_webp: false,
            webp_quality: 82.0,
            max_file_bytes: 512 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ImportProgress {
    pub files_processed: usize,
    pub total_files: usize,
    pub unique_uploaded: usize,
    pub duplicates_skipped: usize,
    pub resumed_skipped: usize,
    pub failed_files: usize,
    pub uploaded_bytes: u64,
    pub current_file: String,
}

#[derive(Debug, Clone, Default)]
pub struct ImportSummary {
    pub files_scanned: usize,
    pub unique_uploaded: usize,
    pub duplicates_skipped: usize,
    pub resumed_skipped: usize,
    pub failed_files: usize,
    pub thumbs_uploaded: usize,
    pub images_compressed: usize,
    pub total_input_bytes: u64,
    pub total_uploaded_bytes: u64,
    pub deduplicated_saved_bytes: u64,
    pub compression_saved_bytes: u64,
}

/// Backward-compatible single-store importer helper.
pub async fn import_folder_to_vault<B: BlobStore>(
    folder: &Path,
    store: &MessageStore,
    cold_store: &B,
    key: &VaultKey,
) -> Result<ImportSummary> {
    let opts = ImportOptions {
        resume: false,
        generate_hot_thumbs: false,
        compress_images_to_webp: false,
        ..Default::default()
    };
    import_folder_two_tier(folder, store, cold_store, cold_store, key, &opts, |_| {}).await
}

/// Walk a legacy ZaloPC media directory deterministically, skip unchanged files already
/// checkpointed in SQLite (`resume`), BLAKE3-deduplicate, optionally compress legacy photos
/// to WebP, upload E2EE thumbnails to `hot_store` and originals to `cold_store`, and report progress.
pub async fn import_folder_two_tier<H, C, F>(
    folder: &Path,
    store: &MessageStore,
    hot_store: &H,
    cold_store: &C,
    key: &VaultKey,
    opts: &ImportOptions,
    mut on_progress: F,
) -> Result<ImportSummary>
where
    H: BlobStore,
    C: BlobStore,
    F: FnMut(&ImportProgress),
{
    if !opts.resume {
        let _ = store.clear_import_checkpoints();
    }

    let files = collect_files_sorted(folder);
    let total_files = files.len();
    let mut summary = ImportSummary::default();

    for (idx, path) in files.iter().enumerate() {
        let rel_path = path
            .strip_prefix(folder)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");

        let Ok(meta) = std::fs::metadata(path) else {
            summary.failed_files += 1;
            emit_progress(&mut on_progress, idx + 1, total_files, &summary, &rel_path);
            continue;
        };
        let file_size = meta.len();
        if file_size == 0 || file_size > opts.max_file_bytes {
            emit_progress(&mut on_progress, idx + 1, total_files, &summary, &rel_path);
            continue;
        }
        let mtime_sec = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);

        summary.files_scanned += 1;

        // Instant O(1) resume skip without reading file bytes from disk
        if opts.resume
            && store
                .is_import_checkpoint_current(&rel_path, file_size as i64, mtime_sec)
                .unwrap_or(false)
        {
            summary.resumed_skipped += 1;
            emit_progress(&mut on_progress, idx + 1, total_files, &summary, &rel_path);
            continue;
        }

        let Ok(raw_data) = tokio::fs::read(path).await else {
            summary.failed_files += 1;
            emit_progress(&mut on_progress, idx + 1, total_files, &summary, &rel_path);
            continue;
        };
        if raw_data.is_empty() {
            emit_progress(&mut on_progress, idx + 1, total_files, &summary, &rel_path);
            continue;
        }

        let orig_size = raw_data.len() as u64;
        summary.total_input_bytes += orig_size;

        let mut mime_type = guess_mime(path).to_string();
        let mut payload = raw_data.clone();
        if opts.compress_images_to_webp && is_compressible_image(path) {
            if let Ok(webp_bytes) = convert_image_to_webp(&raw_data, opts.webp_quality) {
                if !webp_bytes.is_empty() && (webp_bytes.len() as u64) < orig_size {
                    summary.compression_saved_bytes += orig_size - (webp_bytes.len() as u64);
                    summary.images_compressed += 1;
                    mime_type = "image/webp".into();
                    payload = webp_bytes;
                }
            }
        }

        let hash = blake3::hash(&payload).to_hex().to_string();
        let remote_key = format!("media/{}/{}.zrv1", &hash[..2], hash);
        let now_ms = Utc::now().timestamp_millis();

        let already_exists = match store.has_media_blob(&hash) {
            Ok(true) => true,
            Ok(false) => cold_store.exists(&remote_key).await.unwrap_or(false),
            Err(_) => false,
        };
        if already_exists {
            summary.duplicates_skipped += 1;
            summary.deduplicated_saved_bytes += payload.len() as u64;
            let _ = store.save_import_checkpoint(
                &rel_path,
                file_size as i64,
                mtime_sec,
                &hash,
                now_ms,
            );
            emit_progress(&mut on_progress, idx + 1, total_files, &summary, &rel_path);
            continue;
        }

        // Hot Tier: generate & upload E2EE WebP thumbnail for images
        let mut thumb_hash: Option<String> = None;
        if opts.generate_hot_thumbs && is_image_path(path) {
            if let Ok(thumb) =
                generate_webp_thumbnail(&raw_data, opts.thumb_max_px, opts.thumb_webp_quality)
            {
                let th = blake3::hash(&thumb.webp_bytes).to_hex().to_string();
                let thumb_key = format!("thumbs/{}/{}.zrv1", &th[..2], th);
                let exists_remote = hot_store.exists(&thumb_key).await.unwrap_or(false);
                if exists_remote {
                    thumb_hash = Some(th);
                } else if let Ok(sealed_thumb) = key.encrypt(&thumb.webp_bytes) {
                    if hot_store.put(&thumb_key, &sealed_thumb).await.is_ok() {
                        summary.thumbs_uploaded += 1;
                        thumb_hash = Some(th);
                    }
                }
            }
        }

        // Cold Tier: encrypt & upload original (or WebP-compressed) media blob
        let sealed = match key.encrypt(&payload) {
            Ok(s) => s,
            Err(_) => {
                summary.failed_files += 1;
                emit_progress(&mut on_progress, idx + 1, total_files, &summary, &rel_path);
                continue;
            }
        };
        if let Err(e) = cold_store.put(&remote_key, &sealed).await {
            tracing::warn!("Import upload failed for {rel_path}: {e}");
            summary.failed_files += 1;
            emit_progress(&mut on_progress, idx + 1, total_files, &summary, &rel_path);
            continue;
        }

        let orig_filename = path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| hash.clone());
        store.record_media_blob(&MediaBlobMeta {
            blake3_hash: hash.clone(),
            orig_filename,
            mime_type,
            size_bytes: payload.len() as i64,
            remote_key: Some(remote_key),
            tier: "cold".into(),
            created_ts_ms: now_ms,
            thumb_hash,
            vault_status: "uploaded".into(),
            source_url: None,
            retry_count: 0,
        })?;
        let _ = store.save_import_checkpoint(&rel_path, file_size as i64, mtime_sec, &hash, now_ms);

        summary.unique_uploaded += 1;
        summary.total_uploaded_bytes += payload.len() as u64;
        emit_progress(&mut on_progress, idx + 1, total_files, &summary, &rel_path);
    }

    Ok(summary)
}

fn emit_progress<F: FnMut(&ImportProgress)>(
    cb: &mut F,
    files_processed: usize,
    total_files: usize,
    summary: &ImportSummary,
    current_file: &str,
) {
    cb(&ImportProgress {
        files_processed,
        total_files,
        unique_uploaded: summary.unique_uploaded,
        duplicates_skipped: summary.duplicates_skipped,
        resumed_skipped: summary.resumed_skipped,
        failed_files: summary.failed_files,
        uploaded_bytes: summary.total_uploaded_bytes,
        current_file: current_file.to_string(),
    });
}

fn collect_files_sorted(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.is_file() {
                files.push(p);
            }
        }
    }
    files.sort();
    files
}

fn is_image_path(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .as_deref(),
        Some("jpg" | "jpeg" | "png" | "webp" | "gif")
    )
}

fn is_compressible_image(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .as_deref(),
        Some("jpg" | "jpeg" | "png")
    )
}

fn guess_mime(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        Some("gif") => "image/gif",
        Some("mp4") => "video/mp4",
        Some("pdf") => "application/pdf",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blob_store::LocalDirBlobStore;
    use zalo_store::encode_png_from_rgba;

    #[tokio::test]
    async fn importer_deduplicates_identical_photos() {
        let base = std::env::temp_dir().join(format!("zalorust_imp_{}", std::process::id()));
        let src = base.join("legacy_zalo");
        let vault = base.join("vault");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&src).unwrap();

        let photo = b"fake-jpeg-bytes-1234567890";
        std::fs::write(src.join("photo_a.jpg"), photo).unwrap();
        std::fs::write(src.join("photo_a_forwarded.jpg"), photo).unwrap();

        let store = MessageStore::open_in_memory().unwrap();
        let cold = LocalDirBlobStore::new(&vault).unwrap();
        let key = VaultKey::derive_from_passphrase("test-pass", b"salt-12345678901").unwrap();

        let summary = import_folder_to_vault(&src, &store, &cold, &key)
            .await
            .expect("import");
        assert_eq!(summary.files_scanned, 2);
        assert_eq!(summary.unique_uploaded, 1);
        assert_eq!(summary.duplicates_skipped, 1);
        assert_eq!(summary.deduplicated_saved_bytes, photo.len() as u64);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn two_tier_importer_resumes_and_uploads_hot_thumbs() {
        let base = std::env::temp_dir().join(format!("zalorust_imp2_{}", std::process::id()));
        let src = base.join("legacy_photos");
        let hot_dir = base.join("hot");
        let cold_dir = base.join("cold");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&src).unwrap();

        // Create a real 64x64 PNG so thumbnail & optional WebP conversion succeed
        let rgba = vec![120u8; 64 * 64 * 4];
        let png = encode_png_from_rgba(64, 64, &rgba).expect("png");
        std::fs::write(src.join("img1.png"), &png).unwrap();
        std::fs::write(src.join("doc1.pdf"), b"%PDF-1.7 sample").unwrap();

        let store = MessageStore::open_in_memory().unwrap();
        let hot = LocalDirBlobStore::new(&hot_dir).unwrap();
        let cold = LocalDirBlobStore::new(&cold_dir).unwrap();
        let key = VaultKey::derive_from_passphrase("test-pass", b"salt-12345678901").unwrap();
        let opts = ImportOptions {
            resume: true,
            generate_hot_thumbs: true,
            compress_images_to_webp: false,
            ..Default::default()
        };

        let mut progress_ticks = 0usize;
        let run1 = import_folder_two_tier(&src, &store, &hot, &cold, &key, &opts, |_| {
            progress_ticks += 1;
        })
        .await
        .expect("run1");
        assert_eq!(progress_ticks, 2);
        assert_eq!(run1.unique_uploaded, 2);
        assert_eq!(run1.thumbs_uploaded, 1);
        assert_eq!(run1.resumed_skipped, 0);

        // Second run with resume=true must skip both unchanged files immediately
        let run2 = import_folder_two_tier(&src, &store, &hot, &cold, &key, &opts, |_| {})
            .await
            .expect("run2");
        assert_eq!(run2.resumed_skipped, 2);
        assert_eq!(run2.unique_uploaded, 0);

        // Adding a new file imports only the new file
        std::fs::write(src.join("doc2.pdf"), b"%PDF-1.7 new-document").unwrap();
        let run3 = import_folder_two_tier(&src, &store, &hot, &cold, &key, &opts, |_| {})
            .await
            .expect("run3");
        assert_eq!(run3.resumed_skipped, 2);
        assert_eq!(run3.unique_uploaded, 1);

        let _ = std::fs::remove_dir_all(&base);
    }
}
