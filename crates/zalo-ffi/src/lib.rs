//! Platform-agnostic facade ready for iOS (SwiftUI) via Mozilla UniFFI.
//!
//! When building the iOS Zalo client later, compile `zalo-ffi` for `aarch64-apple-ios`,
//! generate Swift bindings via `uniffi-bindgen`, and reuse 100% of `zalo-proto`,
//! `zalo-store`, and `zalo-sync` without rewriting any Zalo protocol or E2EE code.

use std::path::PathBuf;
use std::sync::Mutex;

use anyhow::Result;
use zalo_proto::Session;
use zalo_store::{MessageRecord, MessageStore, StoreStats, ThreadRecord};
use zalo_sync::{LocalDirBlobStore, SyncEngine, VaultKey};

pub struct MobileCore {
    data_dir: PathBuf,
    store: Mutex<MessageStore>,
    session: Mutex<Session>,
}

impl MobileCore {
    pub fn open(data_dir: PathBuf) -> Result<Self> {
        std::fs::create_dir_all(&data_dir)?;
        let store = MessageStore::open(&data_dir.join("messages.db"))?;
        let mut session = Session::new()?;
        let sess_path = data_dir.join("session.json");
        if sess_path.exists() {
            let _ = session.load_from_path(&sess_path);
        }
        Ok(Self {
            data_dir,
            store: Mutex::new(store),
            session: Mutex::new(session),
        })
    }

    pub fn is_logged_in(&self) -> bool {
        self.session
            .lock()
            .map(|s| s.is_logged_in())
            .unwrap_or(false)
    }

    pub fn list_threads(&self, limit: usize) -> Result<Vec<ThreadRecord>> {
        self.store
            .lock()
            .expect("store lock")
            .list_threads(limit)
    }

    pub fn get_messages(&self, thread_id: &str, limit: usize) -> Result<Vec<MessageRecord>> {
        self.store
            .lock()
            .expect("store lock")
            .get_messages(thread_id, limit)
    }

    pub fn search_messages(&self, query: &str, limit: usize) -> Result<Vec<MessageRecord>> {
        self.store
            .lock()
            .expect("store lock")
            .search_messages(query, limit)
    }

    pub fn stats(&self) -> Result<StoreStats> {
        self.store.lock().expect("store lock").stats()
    }

    pub fn data_dir(&self) -> &PathBuf {
        &self.data_dir
    }

    pub async fn sync_local_vault(&self, passphrase: &str) -> Result<(usize, usize)> {
        let key = VaultKey::derive_from_passphrase(passphrase, b"zalorust-vault-v1")?;
        let hot = LocalDirBlobStore::new(self.data_dir.join("vault_hot"))?;
        let cold = LocalDirBlobStore::new(self.data_dir.join("vault_cold"))?;
        let engine = SyncEngine::new(key, hot, cold);
        // Open a dedicated WAL connection so no std::sync::MutexGuard is held across `.await`.
        let store = MessageStore::open(&self.data_dir.join("messages.db"))?;
        let pushed = engine.push_pending_messages(&store).await?;
        let pulled = engine.pull_remote_messages(&store).await?;
        Ok((pushed, pulled))
    }
}
