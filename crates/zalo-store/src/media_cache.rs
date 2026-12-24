//! Bounded LRU content-addressed (BLAKE3) local media cache with a dedicated
//! lightweight thumbnail tier.
//!
//! Prevents disk bloat (unlike official Zalo PC's 50-60GB local folder):
//! - Originals live under `{root}/{shard}/{hash}` up to `max_bytes` (default 2 GB)
//!   with true LRU eviction (mtime updated on read).
//! - Lightweight WebP thumbnails live under `{root}/thumbs/{shard}/{hash}` with a
//!   separate small cap (default 150 MB), so evicting large photos/videos never
//!   destroys instant inline chat previews.

use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::Result;

const DEFAULT_THUMB_CAP_BYTES: u64 = 150 * 1024 * 1024;

#[derive(Debug, Clone, Default)]
pub struct CacheStats {
    pub file_count: usize,
    pub total_bytes: u64,
    pub max_bytes: u64,
    pub thumb_count: usize,
    pub thumb_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct LruMediaCache {
    root: PathBuf,
    max_bytes: u64,
    thumb_max_bytes: u64,
}

impl LruMediaCache {
    pub fn new(root: impl Into<PathBuf>, max_bytes: u64) -> Result<Self> {
        let root = root.into();
        fs::create_dir_all(&root)?;
        fs::create_dir_all(root.join("thumbs"))?;
        Ok(Self {
            root,
            max_bytes,
            thumb_max_bytes: DEFAULT_THUMB_CAP_BYTES,
        })
    }

    pub fn set_max_bytes(&mut self, max_bytes: u64) -> Result<usize> {
        self.max_bytes = max_bytes;
        self.enforce_cap()
    }

    pub fn path_for_hash(&self, blake3_hex: &str) -> PathBuf {
        let shard = &blake3_hex[..blake3_hex.len().min(2)];
        self.root.join(shard).join(blake3_hex)
    }

    pub fn path_for_thumb(&self, blake3_hex: &str) -> PathBuf {
        let shard = &blake3_hex[..blake3_hex.len().min(2)];
        self.root.join("thumbs").join(shard).join(blake3_hex)
    }

    /// Store raw media bytes by BLAKE3 hash (automatic deduplication) and enforce LRU cap.
    pub fn put_bytes(&self, data: &[u8]) -> Result<String> {
        let hash = blake3::hash(data).to_hex().to_string();
        let target = self.path_for_hash(&hash);
        if target.exists() {
            touch_mtime(&target);
        } else {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&target, data)?;
            self.enforce_cap()?;
        }
        Ok(hash)
    }

    /// Read raw media bytes and refresh mtime for true LRU ordering.
    pub fn get_bytes(&self, blake3_hex: &str) -> Result<Option<Vec<u8>>> {
        let target = self.path_for_hash(blake3_hex);
        if !target.exists() {
            return Ok(None);
        }
        touch_mtime(&target);
        Ok(Some(fs::read(&target)?))
    }

    /// Store lightweight WebP thumbnail bytes in the dedicated `thumbs/` partition.
    pub fn put_thumb_bytes(&self, data: &[u8]) -> Result<String> {
        let hash = blake3::hash(data).to_hex().to_string();
        let target = self.path_for_thumb(&hash);
        if target.exists() {
            touch_mtime(&target);
        } else {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&target, data)?;
            self.enforce_thumb_cap()?;
        }
        Ok(hash)
    }

    /// Read thumbnail bytes from `thumbs/` partition and refresh mtime.
    pub fn get_thumb_bytes(&self, blake3_hex: &str) -> Result<Option<Vec<u8>>> {
        let target = self.path_for_thumb(blake3_hex);
        if !target.exists() {
            return Ok(None);
        }
        touch_mtime(&target);
        Ok(Some(fs::read(&target)?))
    }

    pub fn stats(&self) -> Result<CacheStats> {
        let originals = scan_sharded_dir(&self.root, Some("thumbs"))?;
        let thumbs = scan_sharded_dir(&self.root.join("thumbs"), None)?;
        let total_bytes = originals.iter().map(|(_, sz, _)| *sz).sum();
        let thumb_bytes = thumbs.iter().map(|(_, sz, _)| *sz).sum();
        Ok(CacheStats {
            file_count: originals.len(),
            total_bytes,
            max_bytes: self.max_bytes,
            thumb_count: thumbs.len(),
            thumb_bytes,
        })
    }

    /// Evict least-recently-used original files until total original cache size <= `max_bytes`.
    pub fn enforce_cap(&self) -> Result<usize> {
        evict_lru(&self.root, Some("thumbs"), self.max_bytes)
    }

    /// Evict least-recently-used thumbnails if `thumbs/` exceeds `thumb_max_bytes`.
    pub fn enforce_thumb_cap(&self) -> Result<usize> {
        evict_lru(&self.root.join("thumbs"), None, self.thumb_max_bytes)
    }
}

fn touch_mtime(path: &Path) {
    if let Ok(file) = OpenOptions::new().write(true).open(path) {
        let _ = file.set_modified(SystemTime::now());
    }
}

fn evict_lru(base: &Path, skip_dir: Option<&str>, cap_bytes: u64) -> Result<usize> {
    let mut entries = scan_sharded_dir(base, skip_dir)?;
    let mut total: u64 = entries.iter().map(|(_, sz, _)| *sz).sum();
    if total <= cap_bytes {
        return Ok(0);
    }
    entries.sort_by_key(|(_, _, mtime)| *mtime);
    let mut evicted = 0usize;
    for (path, sz, _) in entries {
        if total <= cap_bytes {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(sz);
            evicted += 1;
        }
    }
    Ok(evicted)
}

fn scan_sharded_dir(
    base: &Path,
    skip_dir: Option<&str>,
) -> Result<Vec<(PathBuf, u64, SystemTime)>> {
    let mut out = Vec::new();
    if !base.exists() {
        return Ok(out);
    }
    for shard in fs::read_dir(base)? {
        let shard = shard?;
        if !shard.file_type()?.is_dir() {
            continue;
        }
        if let Some(skip) = skip_dir {
            if shard.file_name().to_str() == Some(skip) {
                continue;
            }
        }
        for item in fs::read_dir(shard.path())? {
            let item = item?;
            let meta = item.metadata()?;
            if meta.is_file() {
                let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                out.push((item.path(), meta.len(), mtime));
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lru_cache_deduplicates_evicts_originals_and_keeps_thumbs() {
        let dir = std::env::temp_dir().join(format!("zalorust_cache_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let cache = LruMediaCache::new(&dir, 150).expect("init cache");

        let th = cache.put_thumb_bytes(&[9u8; 80]).expect("put thumb");
        let h1 = cache.put_bytes(&[1u8; 100]).expect("put 1");
        let h1_dup = cache.put_bytes(&[1u8; 100]).expect("put dup");
        assert_eq!(h1, h1_dup);

        let _h2 = cache.put_bytes(&[2u8; 100]).expect("put 2");
        let stats = cache.stats().expect("stats");
        assert!(stats.total_bytes <= 150);
        assert_eq!(stats.thumb_count, 1);
        assert!(cache.get_thumb_bytes(&th).expect("get thumb").is_some());

        let _ = fs::remove_dir_all(&dir);
    }
}
