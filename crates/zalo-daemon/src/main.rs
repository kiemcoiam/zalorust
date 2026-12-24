//! ZaloRust 24/7 Headless VPS Archiver Daemon & Resumable 2-Tier S3 Media Importer.
//!
//! Zero GUI/X11/OpenGL dependencies (~15-25 MB RAM in Linux Docker).
//! Shares the exact `session.dat`, `config.toml`, and `messages.db` format with `zalo-desktop`.

mod config;
mod secure_store;

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use directories::ProjectDirs;
use zalo_proto::{chat, history, qr, socket, LinkStatus, Session};
use zalo_store::{
    generate_webp_thumbnail, LruMediaCache, MediaBlobMeta, MessageRecord, MessageStore,
};
use zalo_sync::{
    import_folder_two_tier, AnyBlobStore, GoogleDriveBlobStore, ImportOptions, ImportProgress,
    LocalDirBlobStore, OneDriveBlobStore, S3CompatibleStore, SyncEngine, VaultKey,
};

use crate::config::{DaemonConfig, StorageBackend};

const KV_WS_CURSORS: &str = "ws_cursors_v1";
const VAULT_SALT: &[u8] = b"zalorust-vault-v1";

fn default_data_dir() -> PathBuf {
    if let Ok(custom) = std::env::var("ZALORUST_DATA_DIR") {
        if !custom.trim().is_empty() {
            return PathBuf::from(custom);
        }
    }
    ProjectDirs::from("vn", "zalorust", "ZaloRust")
        .map(|d| d.data_local_dir().to_path_buf())
        .unwrap_or_else(|| PathBuf::from("data"))
}

fn print_usage() {
    println!(
        "ZaloRust Headless Daemon & Media Importer v{}\n\
         \n\
         Cach dung:\n\
           zalorust-daemon --daemon                    Chay 24/7 hung tin nhan & archive E2EE\n\
           zalorust-daemon --login                     Dang nhap QR roi luu session.dat va thoat\n\
           zalorust-daemon --import-media <thu_muc>    Quet, loc trung BLAKE3, ma hoa E2EE & upload\n\
         \n\
         Tuy chon cho --import-media:\n\
           --s3                  Day thang len S3 2 tang (Hot thumb + Cold goc) theo config/env\n\
           --compress-webp       Nen anh cu (JPG/PNG) sang WebP neu nho hon ban goc\n\
           --webp-quality <N>    Chat luong WebP 10..95 (mac dinh: 82)\n\
           --no-resume           Bo qua checkpoint SQLite va quet lai tu dau\n\
           --no-thumbs           Khong tao thumbnail WebP tang Nong\n\
         \n\
         Bien moi truong:\n\
           ZALORUST_DATA_DIR, ZALORUST_VAULT_PASS, ZALORUST_USE_S3,\n\
           ZALORUST_HOT_S3_*, ZALORUST_COLD_S3_*, ZALORUST_SYNC_INTERVAL_SECS",
        env!("CARGO_PKG_VERSION")
    );
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,zalo_proto=info,zalo_sync=info".into()),
        )
        .init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        print_usage();
        return Ok(());
    }

    let data_dir = default_data_dir();
    std::fs::create_dir_all(&data_dir)?;

    if args.iter().any(|a| a == "--login") {
        return run_qr_login_only(data_dir).await;
    }

    if let Some(pos) = args.iter().position(|a| a == "--import-media") {
        let folder = args
            .get(pos + 1)
            .ok_or_else(|| anyhow::anyhow!("Thieu duong dan thu muc sau --import-media"))?;
        let use_s3_flag = args.iter().any(|a| a == "--s3");
        let compress_webp = args.iter().any(|a| a == "--compress-webp");
        let no_resume = args.iter().any(|a| a == "--no-resume");
        let no_thumbs = args.iter().any(|a| a == "--no-thumbs");
        let webp_quality = args
            .iter()
            .position(|a| a == "--webp-quality")
            .and_then(|i| args.get(i + 1))
            .and_then(|v| v.parse::<f32>().ok())
            .unwrap_or(82.0)
            .clamp(10.0, 95.0);

        return run_media_import(
            data_dir,
            PathBuf::from(folder),
            use_s3_flag,
            ImportOptions {
                resume: !no_resume,
                generate_hot_thumbs: !no_thumbs,
                thumb_max_px: 320,
                thumb_webp_quality: 78.0,
                compress_images_to_webp: compress_webp,
                webp_quality,
                max_file_bytes: 512 * 1024 * 1024,
            },
        )
        .await;
    }

    // Default or `--daemon`
    run_headless_daemon(data_dir).await
}

async fn run_qr_login_only(data_dir: PathBuf) -> Result<()> {
    println!("=== ZaloRust QR Login (Headless) ===");
    println!("Thu muc du lieu: {}", data_dir.display());
    let mut session = Session::new()?;
    perform_terminal_qr_login(&mut session, &data_dir).await?;
    println!("Hoan tat! Ban co the chay `docker compose up -d` de khoi dong daemon 24/7.");
    Ok(())
}

async fn perform_terminal_qr_login(session: &mut Session, data_dir: &Path) -> Result<()> {
    let ticket = qr::request_qr(session, "vi").await?;
    if let Ok(art) = ticket.render_terminal() {
        println!("\n{art}\n");
    }
    println!("Hay mo Zalo tren dien thoai va quet ma QR o tren...");
    if let Some(name) = qr::wait_for_scan(session, &ticket).await? {
        println!("Da quet tai khoan: {name}. Vui long bam 'Dang nhap' tren dien thoai...");
    }
    qr::confirm_and_bootstrap(session, &ticket).await?;
    secure_store::save_session_secure(session, data_dir)?;
    println!("Dang nhap thanh cong! Da luu phien an toan (session.dat).");
    Ok(())
}

fn touch_heartbeat(data_dir: &Path) {
    let ts = chrono::Utc::now().timestamp().to_string();
    let _ = std::fs::write(data_dir.join(".heartbeat"), ts);
}

/// 24/7 headless archiver mode for VPS / Mini PC (~15-25 MB RAM).
async fn run_headless_daemon(data_dir: PathBuf) -> Result<()> {
    println!(
        "=== ZaloRust 24/7 Headless Archiver Daemon v{} ===",
        env!("CARGO_PKG_VERSION")
    );
    println!("Thu muc du lieu: {}", data_dir.display());

    let cfg = DaemonConfig::load_with_env(&data_dir);
    let store = MessageStore::open(&data_dir.join("messages.db"))?;
    let cache = LruMediaCache::new(data_dir.join("media_cache"), cfg.max_cache_bytes())?;

    let mut session = Session::new()?;
    if let Err(e) = secure_store::load_session_secure(&mut session, &data_dir) {
        tracing::warn!("Khong doc duoc session cu ({e}), se dang nhap QR moi...");
    }

    if !session.is_logged_in() {
        perform_terminal_qr_login(&mut session, &data_dir).await?;
    }

    let own_uid = session.own_uid();
    let mut ws_cursors = store
        .get_kv(KV_WS_CURSORS)?
        .map(|s| history::deserialize_cursors(&s))
        .unwrap_or_default();

    let vault_key = std::env::var("ZALORUST_VAULT_PASS")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .and_then(|p| VaultKey::derive_from_passphrase(&p, VAULT_SALT).ok());

    if vault_key.is_some() {
        let mode = match cfg.sync.effective_backend() {
            StorageBackend::S3 => "S3 2 tang (Hot/Cold)",
            StorageBackend::OneDrive => "OneDrive E2EE Vault",
            StorageBackend::GoogleDrive => "Google Drive E2EE Vault",
            StorageBackend::Local => "Vault cuc bo (vault_hot/vault_cold)",
        };
        tracing::info!(
            "E2EE Vault da mo khoa trong RAM — che do: {mode}, chu ky sync: {}s",
            cfg.sync.auto_sync_interval_secs
        );
    } else {
        tracing::warn!(
            "Chua dat ZALORUST_VAULT_PASS — daemon chi luu SQLite + media_cache, chua day E2EE Vault."
        );
    }

    tracing::info!("Dang ket noi WebSocket real-time cho UID {own_uid}...");
    let mut handle = socket::spawn_with_cursors(session.clone(), ws_cursors.clone());
    touch_heartbeat(&data_dir);

    let sync_secs = cfg.sync.auto_sync_interval_secs.max(10);
    let mut sync_ticker = tokio::time::interval(Duration::from_secs(sync_secs));
    sync_ticker.tick().await;

    let mut heartbeat_ticker = tokio::time::interval(Duration::from_secs(30));
    heartbeat_ticker.tick().await;

    loop {
        tokio::select! {
            _ = shutdown_signal() => {
                tracing::info!("Nhan tin hieu dung — dang flush E2EE Vault lan cuoi...");
                if let Some(ref key) = vault_key {
                    match run_daemon_vault_sync(&data_dir, &cfg, key.clone(), &store, &cache).await {
                        Ok((pushed, pulled, archived)) => {
                            tracing::info!(
                                "Flush cuoi xong: day {pushed} tin, keo {pulled} tin, archive {archived} media."
                            );
                        }
                        Err(e) => tracing::warn!("Flush cuoi gap loi: {e}"),
                    }
                }
                break;
            }
            _ = heartbeat_ticker.tick() => {
                touch_heartbeat(&data_dir);
            }
            _ = sync_ticker.tick() => {
                if let Some(ref key) = vault_key {
                    match run_daemon_vault_sync(&data_dir, &cfg, key.clone(), &store, &cache).await {
                        Ok((pushed, pulled, archived)) => {
                            if pushed > 0 || pulled > 0 || archived > 0 {
                                tracing::info!(
                                    "[E2EE Sync] Day {pushed} tin, keo {pulled} tin, archive {archived} media."
                                );
                            }
                        }
                        Err(e) => tracing::warn!("[E2EE Sync] Loi dong bo dinh ky: {e}"),
                    }
                }
            }
            changed = handle.status_rx.changed() => {
                if changed.is_err() {
                    tracing::warn!("Kenh trang thai WebSocket da dong.");
                    break;
                }
                let st = handle.status_rx.borrow().clone();
                tracing::info!("[WS] Trang thai: {st:?}");
                if let LinkStatus::AuthRejected { code } = st {
                    tracing::error!(
                        "Phien Zalo bi tu choi / het han (ma {code})! Dung tu ket noi lai de bao ve tai khoan. Hay chay `--login` de quet QR lai."
                    );
                    break;
                }
            }
            Some(upd) = handle.cursor_rx.recv() => {
                ws_cursors.insert((upd.cmd, upd.sub_cmd), upd.last_action_id);
                if let Ok(raw) = history::serialize_cursors(&ws_cursors) {
                    let _ = store.set_kv(KV_WS_CURSORS, &raw);
                }
            }
            Some(ev) = handle.event_rx.recv() => {
                let msgs = chat::extract_ws_messages(&ev, &own_uid);
                for m in msgs {
                    let is_group = m.is_group;
                    let is_image = m.is_image();
                    let is_video = m.msg_type == "chat.video.msg" || m.msg_type.contains("video");
                    let rec = MessageRecord {
                        msg_id: m.msg_id,
                        cli_msg_id: m.cli_msg_id,
                        thread_id: m.thread_id,
                        sender_id: m.sender_id,
                        sender_name: m.sender_name,
                        is_self: m.is_self,
                        content: m.content,
                        msg_type: m.msg_type,
                        media_hash: None,
                        media_url: m.media_url,
                        media_thumb_url: m.media_thumb_url,
                        thumb_hash: None,
                        media_filename: m.media_filename,
                        media_size_bytes: m.media_size_bytes,
                        reactions_json: None,
                        is_recalled: false,
                        ts_ms: m.ts_ms,
                        synced_remote: false,
                    };
                    if store.insert_message_with_options(&rec, is_group, false).unwrap_or(false) {
                        tracing::info!("[LUU] [{}] {}: {}", rec.thread_id, rec.sender_name, rec.content);
                        if cfg.cache.auto_download_images {
                            archive_incoming_media(&session, &cfg, &store, &cache, &rec, is_image, is_video).await;
                        }
                    }
                }
            }
        }
    }

    Ok(())
}

async fn archive_incoming_media(
    session: &Session,
    cfg: &DaemonConfig,
    store: &MessageStore,
    cache: &LruMediaCache,
    rec: &MessageRecord,
    is_image: bool,
    is_video: bool,
) {
    if is_video {
        if let Some(ref turl) = rec.media_thumb_url {
            if let Ok(raw) = session.download_trusted_bytes(turl, 4 * 1024 * 1024).await {
                if let Ok(t) = generate_webp_thumbnail(
                    &raw,
                    cfg.cache.thumb_max_px,
                    cfg.cache.thumb_webp_quality,
                ) {
                    if let Ok(th) = cache.put_thumb_bytes(&t.webp_bytes) {
                        let _ = store.attach_thumb_only(&rec.msg_id, &th);
                    }
                }
            }
        }
    }

    let Some(ref url) = rec.media_url else {
        return;
    };
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return;
    }

    let Ok(bytes) = session
        .download_trusted_bytes(url, cfg.max_download_bytes())
        .await
    else {
        return;
    };
    let Ok(mh) = cache.put_bytes(&bytes) else {
        return;
    };
    let th = if is_image {
        generate_webp_thumbnail(
            &bytes,
            cfg.cache.thumb_max_px,
            cfg.cache.thumb_webp_quality,
        )
        .ok()
        .and_then(|t| cache.put_thumb_bytes(&t.webp_bytes).ok())
    } else {
        None
    };
    let _ = store.attach_media_to_message(&rec.msg_id, &mh, th.as_deref());
    let filename = rec
        .media_filename
        .clone()
        .unwrap_or_else(|| if is_image { "photo.jpg".into() } else { "media.bin".into() });
    let _ = store.record_media_blob(&MediaBlobMeta {
        blake3_hash: mh,
        orig_filename: filename.clone(),
        mime_type: guess_mime(&filename).into(),
        size_bytes: bytes.len() as i64,
        remote_key: None,
        tier: "cold".into(),
        created_ts_ms: rec.ts_ms,
        thumb_hash: th,
        vault_status: "pending".into(),
        source_url: Some(url.clone()),
        retry_count: 0,
    });
}

fn build_daemon_stores(
    data_dir: &Path,
    cfg: &DaemonConfig,
    force_s3: bool,
) -> Result<(AnyBlobStore, AnyBlobStore)> {
    let backend = if force_s3 {
        StorageBackend::S3
    } else {
        cfg.sync.effective_backend()
    };
    match backend {
        StorageBackend::S3 => {
            let h_cfg = cfg.sync.hot_s3.to_s3_config().ok_or_else(|| {
                anyhow::anyhow!("Thieu cau hinh Hot S3 (config.toml hoac ZALORUST_HOT_S3_*)")
            })?;
            let c_cfg = cfg.sync.cold_s3.to_s3_config().ok_or_else(|| {
                anyhow::anyhow!("Thieu cau hinh Cold S3 (config.toml hoac ZALORUST_COLD_S3_*)")
            })?;
            Ok((
                AnyBlobStore::S3(S3CompatibleStore::new(h_cfg)?),
                AnyBlobStore::S3(S3CompatibleStore::new(c_cfg)?),
            ))
        }
        StorageBackend::OneDrive => {
            let od_cfg = cfg.sync.onedrive.to_onedrive_config().ok_or_else(|| {
                anyhow::anyhow!(
                    "Thieu cau hinh OneDrive (hay dang nhap OneDrive trong ZaloRust Desktop hoac dat ZALORUST_ONEDRIVE_*)"
                )
            })?;
            let store = AnyBlobStore::OneDrive(OneDriveBlobStore::new(od_cfg)?);
            Ok((store.clone(), store))
        }
        StorageBackend::GoogleDrive => {
            let gd_cfg = cfg.sync.gdrive.to_gdrive_config().ok_or_else(|| {
                anyhow::anyhow!(
                    "Thieu cau hinh Google Drive (hay dang nhap Google Drive trong ZaloRust Desktop hoac dat ZALORUST_GDRIVE_*)"
                )
            })?;
            let store = AnyBlobStore::GoogleDrive(GoogleDriveBlobStore::new(gd_cfg)?);
            Ok((store.clone(), store))
        }
        StorageBackend::Local => Ok((
            AnyBlobStore::Local(LocalDirBlobStore::new(data_dir.join("vault_hot"))?),
            AnyBlobStore::Local(LocalDirBlobStore::new(data_dir.join("vault_cold"))?),
        )),
    }
}

async fn run_daemon_vault_sync(
    data_dir: &Path,
    cfg: &DaemonConfig,
    key: VaultKey,
    store: &MessageStore,
    cache: &LruMediaCache,
) -> Result<(usize, usize, usize)> {
    let (hot, cold) = build_daemon_stores(data_dir, cfg, false)?;
    let engine = SyncEngine::new(key, hot, cold);
    let pushed = engine.push_pending_messages(store).await?;
    let pulled = engine.pull_remote_messages(store).await?;
    let archived = if cfg.sync.auto_archive_media {
        engine.drain_pending_media_archive(store, cache, 25).await?
    } else {
        0
    };
    Ok((pushed, pulled, archived))
}

async fn run_media_import(
    data_dir: PathBuf,
    folder: PathBuf,
    force_s3: bool,
    opts: ImportOptions,
) -> Result<()> {
    if !folder.exists() {
        bail!("Thu muc khong ton tai: {}", folder.display());
    }
    let passphrase = std::env::var("ZALORUST_VAULT_PASS")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            anyhow::anyhow!(
                "Vui long dat bien moi truong ZALORUST_VAULT_PASS truoc khi chay --import-media!"
            )
        })?;

    let cfg = DaemonConfig::load_with_env(&data_dir);
    let store = MessageStore::open(&data_dir.join("messages.db"))?;
    let key = VaultKey::derive_from_passphrase(&passphrase, VAULT_SALT)?;
    let backend = if force_s3 {
        StorageBackend::S3
    } else {
        cfg.sync.effective_backend()
    };

    println!("=== ZaloRust Media Importer (2-Tier E2EE + Resume) ===");
    println!("Nguon        : {}", folder.display());
    println!(
        "Che do dich  : {}",
        match backend {
            StorageBackend::S3 => "S3 2 tang (Hot thumb + Cold goc)",
            StorageBackend::OneDrive => "OneDrive E2EE Vault",
            StorageBackend::GoogleDrive => "Google Drive E2EE Vault",
            StorageBackend::Local => "Local Vault (vault_hot + vault_cold)",
        }
    );
    println!(
        "Resume       : {} | WebP nen anh cu: {} (q={:.0})",
        if opts.resume { "BAT" } else { "TAT" },
        if opts.compress_images_to_webp {
            "BAT"
        } else {
            "TAT"
        },
        opts.webp_quality
    );

    let mut last_print = Instant::now() - Duration::from_secs(1);
    let mut progress_cb = |p: &ImportProgress| {
        if last_print.elapsed() >= Duration::from_millis(200)
            || p.files_processed >= p.total_files
        {
            last_print = Instant::now();
            let pct = if p.total_files > 0 {
                (p.files_processed as f64 / p.total_files as f64) * 100.0
            } else {
                100.0
            };
            let filled = ((pct / 100.0) * 20.0).round() as usize;
            let bar: String = (0..20)
                .map(|i| if i < filled { '#' } else { '-' })
                .collect();
            let mb = p.uploaded_bytes as f64 / (1024.0 * 1024.0);
            print!(
                "\r[{bar}] {pct:5.1}% | {}/{} | +{} moi | ={} trung | >>{} resume | {:.1} MB   ",
                p.files_processed,
                p.total_files,
                p.unique_uploaded,
                p.duplicates_skipped,
                p.resumed_skipped,
                mb
            );
            let _ = std::io::stdout().flush();
        }
    };

    let (hot, cold) = build_daemon_stores(&data_dir, &cfg, force_s3)?;
    let summary =
        import_folder_two_tier(&folder, &store, &hot, &cold, &key, &opts, &mut progress_cb).await?;

    println!("\n\n=== KET QUA GOM MEDIA ===");
    println!("Tong file da quet        : {}", summary.files_scanned);
    println!("File bo qua (Resume)     : {}", summary.resumed_skipped);
    println!("File duy nhat da upload  : {}", summary.unique_uploaded);
    println!("Thumbnail Hot da upload  : {}", summary.thumbs_uploaded);
    println!("File trung da bo qua     : {}", summary.duplicates_skipped);
    println!("File loi (bo qua)        : {}", summary.failed_files);
    println!(
        "Tong dung luong doc vao  : {:.2} MB",
        summary.total_input_bytes as f64 / (1024.0 * 1024.0)
    );
    println!(
        "Tong dung luong upload   : {:.2} MB",
        summary.total_uploaded_bytes as f64 / (1024.0 * 1024.0)
    );
    println!(
        "Tiet kiem nho loc trung  : {:.2} MB",
        summary.deduplicated_saved_bytes as f64 / (1024.0 * 1024.0)
    );
    if summary.images_compressed > 0 {
        println!(
            "Tiet kiem nho nen WebP   : {:.2} MB ({} anh)",
            summary.compression_saved_bytes as f64 / (1024.0 * 1024.0),
            summary.images_compressed
        );
    }
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}

fn guess_mime(filename: &str) -> &'static str {
    match filename
        .rsplit('.')
        .next()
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
