//! End-to-End Encrypted (E2EE) multi-device sync & 50-100GB+ media archival engine.
//!
//! Supports:
//! - Hot tier (text deltas + lightweight WebP thumbnails) -> Cloudflare R2 Free 10GB (or VPS)
//! - Cold tier (50-100GB+ original photos/videos/files) -> Self-hosted VPS MinIO/RustFS, Backblaze B2, or R2
//! - Client-side XChaCha20-Poly1305 encryption before any byte leaves your device.

pub mod blob_store;
pub mod e2ee;
pub mod gdrive;
pub mod importer;
pub mod oauth;
pub mod onedrive;

use anyhow::Result;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use zalo_store::{LruMediaCache, MessageRecord, MessageStore};

pub use blob_store::{BlobStore, LocalDirBlobStore, S3Config, S3CompatibleStore};
pub use e2ee::VaultKey;
pub use gdrive::{GoogleDriveBlobStore, GoogleDriveConfig};
pub use importer::{
    import_folder_to_vault, import_folder_two_tier, ImportOptions, ImportProgress, ImportSummary,
};
pub use oauth::{run_loopback_pkce_flow, OAuthProvider, OAuthTokenSet};
pub use onedrive::{OneDriveBlobStore, OneDriveConfig};

/// Unified runtime blob store enum covering Local/NAS, S3/R2/B2/MinIO, OneDrive, and Google Drive.
#[derive(Clone)]
pub enum AnyBlobStore {
    Local(LocalDirBlobStore),
    S3(S3CompatibleStore),
    OneDrive(OneDriveBlobStore),
    GoogleDrive(GoogleDriveBlobStore),
}

impl BlobStore for AnyBlobStore {
    async fn put(&self, key: &str, data: &[u8]) -> Result<()> {
        match self {
            Self::Local(s) => s.put(key, data).await,
            Self::S3(s) => s.put(key, data).await,
            Self::OneDrive(s) => s.put(key, data).await,
            Self::GoogleDrive(s) => s.put(key, data).await,
        }
    }

    async fn get(&self, key: &str) -> Result<Option<Vec<u8>>> {
        match self {
            Self::Local(s) => s.get(key).await,
            Self::S3(s) => s.get(key).await,
            Self::OneDrive(s) => s.get(key).await,
            Self::GoogleDrive(s) => s.get(key).await,
        }
    }

    async fn exists(&self, key: &str) -> Result<bool> {
        match self {
            Self::Local(s) => s.exists(key).await,
            Self::S3(s) => s.exists(key).await,
            Self::OneDrive(s) => s.exists(key).await,
            Self::GoogleDrive(s) => s.exists(key).await,
        }
    }

    async fn list_prefix(&self, prefix: &str) -> Result<Vec<String>> {
        match self {
            Self::Local(s) => s.list_prefix(prefix).await,
            Self::S3(s) => s.list_prefix(prefix).await,
            Self::OneDrive(s) => s.list_prefix(prefix).await,
            Self::GoogleDrive(s) => s.list_prefix(prefix).await,
        }
    }
}

/// Encrypted incremental delta batch uploaded to the hot tier (`deltas/{ts}_{count}.zrv1`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MessageDeltaBatch {
    pub version: u32,
    pub exported_at_ms: i64,
    pub messages: Vec<MessageRecord>,
}

/// Coordinates E2EE sync between local `MessageStore` and two-tier remote `BlobStore`s.
pub struct SyncEngine<H: BlobStore, C: BlobStore> {
    pub key: VaultKey,
    pub hot_store: H,
    pub cold_store: C,
}

impl<H: BlobStore, C: BlobStore> SyncEngine<H, C> {
    pub fn new(key: VaultKey, hot_store: H, cold_store: C) -> Self {
        Self {
            key,
            hot_store,
            cold_store,
        }
    }

    /// Push all unsynced local messages as a single E2EE delta batch to the hot store.
    pub async fn push_pending_messages(&self, store: &MessageStore) -> Result<usize> {
        let pending = store.pending_sync_messages(500)?;
        if pending.is_empty() {
            return Ok(0);
        }
        let ids: Vec<String> = pending.iter().map(|m| m.msg_id.clone()).collect();
        let batch = MessageDeltaBatch {
            version: 1,
            exported_at_ms: Utc::now().timestamp_millis(),
            messages: pending,
        };
        let plain = serde_json::to_vec(&batch)?;
        let sealed = self.key.encrypt(&plain)?;
        let key = format!("deltas/{}_{}.zrv1", batch.exported_at_ms, ids.len());
        self.hot_store.put(&key, &sealed).await?;
        store.mark_messages_synced(&ids)?;
        let _ = store.mark_pulled_delta(&key, batch.exported_at_ms);
        Ok(ids.len())
    }

    /// Pull & decrypt new remote delta batches into the local SQLite database
    /// (skips delta keys already processed locally to keep periodic auto-sync O(new)).
    pub async fn pull_remote_messages(&self, store: &MessageStore) -> Result<usize> {
        let keys = self.hot_store.list_prefix("deltas/").await?;
        let mut inserted = 0usize;
        for key in keys {
            if store.has_pulled_delta(&key)? {
                continue;
            }
            if let Some(sealed) = self.hot_store.get(&key).await? {
                let plain = self.key.decrypt(&sealed)?;
                let batch: MessageDeltaBatch = serde_json::from_slice(&plain)?;
                for mut m in batch.messages {
                    m.synced_remote = true;
                    if store.insert_message(&m)? {
                        inserted += 1;
                    }
                }
                let _ = store.mark_pulled_delta(&key, Utc::now().timestamp_millis());
            }
        }
        Ok(inserted)
    }

    /// Deduplicate (BLAKE3), encrypt, and store a WebP thumbnail on the hot tier.
    pub async fn archive_thumbnail_blob(&self, raw_webp: &[u8]) -> Result<(String, bool)> {
        let hash = blake3::hash(raw_webp).to_hex().to_string();
        let remote_key = format!("thumbs/{}/{}.zrv1", &hash[..2], hash);
        if self.hot_store.exists(&remote_key).await? {
            return Ok((hash, false));
        }
        let sealed = self.key.encrypt(raw_webp)?;
        self.hot_store.put(&remote_key, &sealed).await?;
        Ok((hash, true))
    }

    /// Fetch and decrypt a WebP thumbnail on demand from the hot tier.
    pub async fn fetch_thumbnail_blob(&self, thumb_hash: &str) -> Result<Option<Vec<u8>>> {
        let remote_key = format!("thumbs/{}/{}.zrv1", &thumb_hash[..2], thumb_hash);
        let Some(sealed) = self.hot_store.get(&remote_key).await? else {
            return Ok(None);
        };
        Ok(Some(self.key.decrypt(&sealed)?))
    }

    /// Deduplicate (BLAKE3), encrypt, and store an original media blob on the cold tier (VPS/B2/R2).
    pub async fn archive_media_blob(&self, raw_bytes: &[u8]) -> Result<(String, bool)> {
        let hash = blake3::hash(raw_bytes).to_hex().to_string();
        let remote_key = format!("media/{}/{}.zrv1", &hash[..2], hash);
        if self.cold_store.exists(&remote_key).await? {
            return Ok((hash, false));
        }
        let sealed = self.key.encrypt(raw_bytes)?;
        self.cold_store.put(&remote_key, &sealed).await?;
        Ok((hash, true))
    }

    /// Fetch and decrypt an original media blob on demand from the cold tier.
    pub async fn fetch_media_blob(&self, blake3_hash: &str) -> Result<Option<Vec<u8>>> {
        let remote_key = format!("media/{}/{}.zrv1", &blake3_hash[..2], blake3_hash);
        let Some(sealed) = self.cold_store.get(&remote_key).await? else {
            return Ok(None);
        };
        Ok(Some(self.key.decrypt(&sealed)?))
    }

    /// Drain pending locally-cached media blobs (`vault_status = 'pending'`) and push
    /// E2EE copies (thumbnail -> Hot Tier, original -> Cold Tier) before Zalo CDN links expire.
    pub async fn drain_pending_media_archive(
        &self,
        store: &MessageStore,
        cache: &LruMediaCache,
        batch_limit: usize,
    ) -> Result<usize> {
        let pending = store.pending_vault_media(batch_limit)?;
        let mut archived = 0usize;

        for item in pending {
            let Some(raw) = cache.get_bytes(&item.blake3_hash)? else {
                let _ = store.mark_media_vault_failed(&item.blake3_hash);
                continue;
            };

            if let Some(ref th) = item.thumb_hash {
                if let Ok(Some(thumb_bytes)) = cache.get_thumb_bytes(th) {
                    if let Err(e) = self.archive_thumbnail_blob(&thumb_bytes).await {
                        tracing::warn!("Vault thumb archive failed for {th}: {e}");
                    }
                }
            }

            match self.archive_media_blob(&raw).await {
                Ok((hash, _)) => {
                    let remote_key = format!("media/{}/{}.zrv1", &hash[..2], hash);
                    store.mark_media_vault_uploaded(&item.blake3_hash, &remote_key)?;
                    archived += 1;
                }
                Err(e) => {
                    tracing::warn!("Vault media archive failed for {}: {e}", item.blake3_hash);
                    let _ = store.mark_media_vault_failed(&item.blake3_hash);
                }
            }
        }

        Ok(archived)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zalo_store::MediaBlobMeta;

    #[tokio::test]
    async fn drains_pending_media_and_thumbnail_to_e2ee_vault() {
        let base = std::env::temp_dir().join(format!("zalorust_vault_q_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);

        let store = MessageStore::open_in_memory().expect("store");
        let cache = LruMediaCache::new(base.join("cache"), 10 * 1024 * 1024).expect("cache");
        let hot = LocalDirBlobStore::new(base.join("hot")).expect("hot");
        let cold = LocalDirBlobStore::new(base.join("cold")).expect("cold");
        let key = VaultKey::derive_from_passphrase("secret-pass", b"salt-12345678901").expect("k");
        let engine = SyncEngine::new(key, hot, cold);

        let orig = b"original-photo-bytes-from-zalo-cdn";
        let thumb = b"RIFFxxxxWEBPthumb";
        let h_orig = cache.put_bytes(orig).expect("put orig");
        let h_thumb = cache.put_thumb_bytes(thumb).expect("put thumb");

        store
            .record_media_blob(&MediaBlobMeta {
                blake3_hash: h_orig.clone(),
                orig_filename: "pic.jpg".into(),
                mime_type: "image/jpeg".into(),
                size_bytes: orig.len() as i64,
                remote_key: None,
                tier: "cold".into(),
                created_ts_ms: 1_700_000_000_000,
                thumb_hash: Some(h_thumb.clone()),
                vault_status: "pending".into(),
                source_url: Some("https://f1.zdn.vn/pic.jpg".into()),
                retry_count: 0,
            })
            .expect("record");

        let count = engine
            .drain_pending_media_archive(&store, &cache, 10)
            .await
            .expect("drain");
        assert_eq!(count, 1);
        assert!(store.pending_vault_media(10).expect("pending").is_empty());

        let restored_orig = engine
            .fetch_media_blob(&h_orig)
            .await
            .expect("fetch orig")
            .expect("some orig");
        assert_eq!(restored_orig, orig);

        let restored_thumb = engine
            .fetch_thumbnail_blob(&h_thumb)
            .await
            .expect("fetch thumb")
            .expect("some thumb");
        assert_eq!(restored_thumb, thumb);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn incremental_delta_sync_skips_already_pulled_batches() {
        let base = std::env::temp_dir().join(format!("zalorust_delta_q_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);

        let store_a = MessageStore::open_in_memory().expect("store a");
        let store_b = MessageStore::open_in_memory().expect("store b");
        let hot = LocalDirBlobStore::new(base.join("hot")).expect("hot");
        let cold = LocalDirBlobStore::new(base.join("cold")).expect("cold");
        let key = VaultKey::derive_from_passphrase("sync-pass", b"salt-12345678901").expect("k");
        let engine = SyncEngine::new(key, hot, cold);

        let mk_msg = |id: &str, txt: &str, ts: i64| MessageRecord {
            msg_id: id.into(),
            cli_msg_id: None,
            thread_id: "t1".into(),
            sender_id: "u1".into(),
            sender_name: "A".into(),
            is_self: false,
            content: txt.into(),
            msg_type: "webchat".into(),
            media_hash: None,
            media_url: None,
            media_thumb_url: None,
            thumb_hash: None,
            media_filename: None,
            media_size_bytes: None,
            reactions_json: None,
            is_recalled: false,
            ts_ms: ts,
            synced_remote: false,
        };

        store_a.insert_message(&mk_msg("m1", "Xin chào", 1000)).unwrap();
        assert_eq!(engine.push_pending_messages(&store_a).await.unwrap(), 1);
        // Device A should not re-pull its own delta
        assert_eq!(engine.pull_remote_messages(&store_a).await.unwrap(), 0);
        // Device B pulls it once
        assert_eq!(engine.pull_remote_messages(&store_b).await.unwrap(), 1);
        // Second pull on B skips already-processed delta
        assert_eq!(engine.pull_remote_messages(&store_b).await.unwrap(), 0);

        // New message pushed by A -> B pulls only the new one
        store_a.insert_message(&mk_msg("m2", "Tin thứ 2", 2000)).unwrap();
        assert_eq!(engine.push_pending_messages(&store_a).await.unwrap(), 1);
        assert_eq!(engine.pull_remote_messages(&store_b).await.unwrap(), 1);

        let _ = std::fs::remove_dir_all(&base);
    }
}
