#![cfg_attr(all(not(debug_assertions), target_os = "windows"), windows_subsystem = "windows")]
//! ZaloRust Desktop Client (egui/eframe) + 24/7 Headless VPS Archiver Daemon + Media Importer.

mod app;
mod config;
mod emoji;
mod notify;
mod phone_sync;
mod secure_store;
mod theme;
mod tray;
mod updater;
mod wallpaper;
mod worker;

use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;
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

use crate::config::{AppConfig, StorageBackend};

const KV_WS_CURSORS: &str = "ws_cursors_v1";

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

fn desktop_window_title() -> String {
    format!("ZaloBT — Bảo Thuận v{}", updater::CURRENT_VERSION)
}

#[cfg(target_os = "windows")]
struct SingleInstanceGuard(windows_sys::Win32::Foundation::HANDLE);

#[cfg(target_os = "windows")]
impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Valid mutex handle returned by CreateMutexW.
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(self.0);
            }
        }
    }
}

/// Acquire a per-user Windows named mutex so launching a second ZaloBT GUI window
/// simply brings the existing window to the foreground instead of colliding on SQLite.
#[cfg(target_os = "windows")]
fn try_acquire_single_instance() -> Option<SingleInstanceGuard> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Threading::CreateMutexW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FindWindowW, SetForegroundWindow, ShowWindow, SW_RESTORE, SW_SHOW,
    };

    let name: Vec<u16> = OsStr::new("Local\\ZaloBT_Desktop_SingleInstance_v1")
        .encode_wide()
        .chain(Some(0))
        .collect();
    // SAFETY: Valid null-terminated UTF-16 mutex name.
    let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
    if handle.is_null() {
        return Some(SingleInstanceGuard(std::ptr::null_mut()));
    }
    // SAFETY: Standard Win32 error check immediately following CreateMutexW.
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        let title: Vec<u16> = OsStr::new(&desktop_window_title())
            .encode_wide()
            .chain(Some(0))
            .collect();
        // SAFETY: Valid null-terminated UTF-16 window title; FindWindowW handles null gracefully.
        unsafe {
            let hwnd = FindWindowW(std::ptr::null(), title.as_ptr());
            if !hwnd.is_null() {
                ShowWindow(hwnd, SW_SHOW);
                ShowWindow(hwnd, SW_RESTORE);
                SetForegroundWindow(hwnd);
            }
            windows_sys::Win32::Foundation::CloseHandle(handle);
        }
        return None;
    }
    Some(SingleInstanceGuard(handle))
}

#[cfg(not(target_os = "windows"))]
struct SingleInstanceGuard;

#[cfg(not(target_os = "windows"))]
fn try_acquire_single_instance() -> Option<SingleInstanceGuard> {
    Some(SingleInstanceGuard)
}

#[cfg(target_os = "windows")]
fn attach_parent_console_if_cli() {
    use windows_sys::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
    // SAFETY: Standard Win32 call allowing GUI-subsystem release exe to print to parent PowerShell/CMD when invoked with CLI flags.
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

#[cfg(not(target_os = "windows"))]
fn attach_parent_console_if_cli() {}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let is_cli = args.iter().any(|a| a == "--daemon" || a == "--import-media");
    if is_cli {
        attach_parent_console_if_cli();
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info,zalo_proto=info".into()),
        )
        .init();

    let data_dir = default_data_dir();
    std::fs::create_dir_all(&data_dir)?;

    if args.iter().any(|a| a == "--daemon") {
        let rt = tokio::runtime::Runtime::new()?;
        return rt.block_on(run_headless_daemon(data_dir));
    }

    if let Some(pos) = args.iter().position(|a| a == "--import-media") {
        let folder = args
            .get(pos + 1)
            .ok_or_else(|| anyhow::anyhow!("Thiếu đường dẫn thư mục sau --import-media"))?;
        let passphrase = std::env::var("ZALORUST_VAULT_PASS")
            .unwrap_or_else(|_| "zalorust-default-change-me".into());
        let use_s3 = args.iter().any(|a| a == "--s3");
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

        let rt = tokio::runtime::Runtime::new()?;
        return rt.block_on(run_media_import(
            data_dir,
            PathBuf::from(folder),
            passphrase,
            use_s3,
            ImportOptions {
                resume: !no_resume,
                generate_hot_thumbs: !no_thumbs,
                thumb_max_px: 320,
                thumb_webp_quality: 78.0,
                compress_images_to_webp: compress_webp,
                webp_quality,
                max_file_bytes: 512 * 1024 * 1024,
            },
        ));
    }

    // Prevent two GUI instances from fighting over SQLite lock; bring existing window up instead.
    let _single_instance = match try_acquire_single_instance() {
        Some(guard) => guard,
        None => return Ok(()),
    };

    // Default: Launch ultra-lightweight egui native desktop window
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(desktop_window_title())
            .with_inner_size([1140.0, 740.0])
            .with_min_inner_size([820.0, 540.0])
            .with_icon(Arc::new(build_window_icon())),
        ..Default::default()
    };

    let res = eframe::run_native(
        "ZaloBT",
        options,
        Box::new(move |cc| Ok(Box::new(app::ZaloApp::new(cc, data_dir)))),
    )
    .map_err(|e| anyhow::anyhow!("eframe error: {e}"));
    // Drop mutex before hard exit so an auto-update installer can immediately launch the new version.
    drop(_single_instance);
    if res.is_ok() {
        std::process::exit(0);
    }
    res
}

fn build_window_icon() -> egui::IconData {
    // Decode the embedded 64x64 crisp anti-aliased "BT" PNG entry from assets/zalorust.ico
    const ICO_BYTES: &[u8] = include_bytes!("../../../assets/zalorust.ico");
    if let Some((w, h, rgba)) = decode_ico_png_entry(ICO_BYTES, 64)
        .or_else(|| decode_ico_png_entry(ICO_BYTES, 32))
    {
        return egui::IconData {
            rgba,
            width: w,
            height: h,
        };
    }
    egui::IconData {
        rgba: vec![13, 148, 136, 255],
        width: 1,
        height: 1,
    }
}

pub(crate) fn decode_ico_png_entry(ico: &[u8], preferred_size: u8) -> Option<(u32, u32, Vec<u8>)> {
    if ico.len() < 6 {
        return None;
    }
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    let mut best: Option<(usize, usize)> = None;
    for i in 0..count {
        let base = 6 + i * 16;
        if base + 16 > ico.len() {
            break;
        }
        let w = ico[base];
        let size = u32::from_le_bytes([ico[base + 8], ico[base + 9], ico[base + 10], ico[base + 11]])
            as usize;
        let offset = u32::from_le_bytes([
            ico[base + 12],
            ico[base + 13],
            ico[base + 14],
            ico[base + 15],
        ]) as usize;
        if offset + size <= ico.len() {
            if w == preferred_size {
                best = Some((offset, size));
                break;
            }
            if best.is_none() {
                best = Some((offset, size));
            }
        }
    }
    let (off, sz) = best?;
    zalo_store::decode_rgba(&ico[off..off + sz]).ok()
}

/// 24/7 headless archiver mode for VPS / Mini PC (~15-20MB RAM).
async fn run_headless_daemon(data_dir: PathBuf) -> Result<()> {
    println!("=== ZaloRust 24/7 Headless Archiver Daemon ===");
    println!("Thư mục dữ liệu: {}", data_dir.display());

    let cfg = AppConfig::load_from_dir(&data_dir);
    let store = MessageStore::open(&data_dir.join("messages.db"))?;
    let cache = LruMediaCache::new(data_dir.join("media_cache"), cfg.max_cache_bytes())?;

    let mut session = Session::new()?;
    if let Err(e) = secure_store::load_session_secure(&mut session, &data_dir) {
        eprintln!("! Không đọc được session cũ ({e}), sẽ đăng nhập QR mới...");
    }

    if !session.is_logged_in() {
        let ticket = qr::request_qr(&session, "vi").await?;
        if let Ok(art) = ticket.render_terminal() {
            println!("\n{art}\n");
        }
        println!("Hãy mở Zalo trên điện thoại và quét mã QR ở trên...");
        if let Some(name) = qr::wait_for_scan(&session, &ticket).await? {
            println!("Đã quét tài khoản: {name}. Vui lòng bấm Đăng nhập trên điện thoại...");
        }
        qr::confirm_and_bootstrap(&mut session, &ticket).await?;
        secure_store::save_session_secure(&session, &data_dir)?;
        println!("Đăng nhập thành công! Đã lưu phiên an toàn.");
    }

    let own_uid = session.own_uid();
    let mut ws_cursors = store
        .get_kv(KV_WS_CURSORS)?
        .map(|s| history::deserialize_cursors(&s))
        .unwrap_or_default();

    let vault_key = std::env::var("ZALORUST_VAULT_PASS")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .and_then(|p| VaultKey::derive_from_passphrase(&p, b"zalorust-vault-v1").ok());

    println!("Đang kết nối WebSocket real-time cho UID {own_uid}...");
    let mut handle = socket::spawn_with_cursors(session.clone(), ws_cursors.clone());

    loop {
        tokio::select! {
            changed = handle.status_rx.changed() => {
                if changed.is_err() {
                    break;
                }
                let st = handle.status_rx.borrow().clone();
                println!("[WS] Trạng thái: {st:?}");
                if let LinkStatus::AuthRejected { code } = st {
                    eprintln!("! Phiên Zalo đã hết hạn / bị ngắt (mã {code}). Dừng daemon để tránh spam reconnect.");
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
                        println!("[LƯU] [{}] {}: {}", rec.thread_id, rec.sender_name, rec.content);
                        if let Some(ref url) = rec.media_url {
                            if let Ok(bytes) = session.download_trusted_bytes(url, cfg.max_download_bytes()).await {
                                if let Ok(mh) = cache.put_bytes(&bytes) {
                                    let th = if is_image {
                                        generate_webp_thumbnail(&bytes, cfg.cache.thumb_max_px, cfg.cache.thumb_webp_quality)
                                            .ok()
                                            .and_then(|t| cache.put_thumb_bytes(&t.webp_bytes).ok())
                                    } else {
                                        None
                                    };
                                    let _ = store.attach_media_to_message(&rec.msg_id, &mh, th.as_deref());
                                    let _ = store.record_media_blob(&MediaBlobMeta {
                                        blake3_hash: mh,
                                        orig_filename: rec.media_filename.clone().unwrap_or_else(|| "media.bin".into()),
                                        mime_type: "application/octet-stream".into(),
                                        size_bytes: bytes.len() as i64,
                                        remote_key: None,
                                        tier: "cold".into(),
                                        created_ts_ms: rec.ts_ms,
                                        thumb_hash: th,
                                        vault_status: "pending".into(),
                                        source_url: Some(url.clone()),
                                        retry_count: 0,
                                    });
                                    if let Some(ref key) = vault_key {
                                        if let (Ok(hot), Ok(cold)) = (
                                            LocalDirBlobStore::new(data_dir.join("vault_hot")),
                                            LocalDirBlobStore::new(data_dir.join("vault_cold")),
                                        ) {
                                            let engine = SyncEngine::new(key.clone(), hot, cold);
                                            let _ = engine.drain_pending_media_archive(&store, &cache, 5).await;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

/// Scan legacy ZaloPC media folder (50-60GB), BLAKE3-deduplicate, resume checkpoints,
/// optionally compress images to WebP, and encrypt into 2-tier Local or S3 vault.
async fn run_media_import(
    data_dir: PathBuf,
    folder: PathBuf,
    passphrase: String,
    force_s3: bool,
    opts: ImportOptions,
) -> Result<()> {
    if !folder.exists() {
        bail!("Thư mục không tồn tại: {}", folder.display());
    }
    let cfg = AppConfig::load_from_dir(&data_dir);
    let backend = if force_s3 {
        StorageBackend::S3
    } else {
        cfg.sync.effective_backend()
    };
    println!("Đang quét & lọc trùng BLAKE3 thư mục: {}", folder.display());

    let store = MessageStore::open(&data_dir.join("messages.db"))?;
    let key = VaultKey::derive_from_passphrase(&passphrase, b"zalorust-vault-v1")?;

    let mut last_print = Instant::now() - Duration::from_secs(1);
    let mut progress_cb = |p: &ImportProgress| {
        if last_print.elapsed() >= Duration::from_millis(200) || p.files_processed >= p.total_files
        {
            last_print = Instant::now();
            let pct = if p.total_files > 0 {
                (p.files_processed as f64 / p.total_files as f64) * 100.0
            } else {
                100.0
            };
            print!(
                "\r[{pct:5.1}%] {}/{} | +{} mới | ={} trùng | >>{} resume | {:.1} MB   ",
                p.files_processed,
                p.total_files,
                p.unique_uploaded,
                p.duplicates_skipped,
                p.resumed_skipped,
                p.uploaded_bytes as f64 / (1024.0 * 1024.0)
            );
            let _ = std::io::stdout().flush();
        }
    };

    let (hot, cold) = match backend {
        StorageBackend::S3 => {
            let h_cfg = cfg
                .sync
                .hot_s3
                .to_s3_config()
                .ok_or_else(|| anyhow::anyhow!("Thiếu cấu hình Hot S3 trong config.toml"))?;
            let c_cfg = cfg
                .sync
                .cold_s3
                .to_s3_config()
                .ok_or_else(|| anyhow::anyhow!("Thiếu cấu hình Cold S3 trong config.toml"))?;
            (
                AnyBlobStore::S3(S3CompatibleStore::new(h_cfg)?),
                AnyBlobStore::S3(S3CompatibleStore::new(c_cfg)?),
            )
        }
        StorageBackend::OneDrive => {
            let od = cfg
                .sync
                .onedrive
                .to_onedrive_config()
                .ok_or_else(|| anyhow::anyhow!("Chưa đăng nhập OneDrive trong Cài đặt"))?;
            let s = AnyBlobStore::OneDrive(OneDriveBlobStore::new(od)?);
            (s.clone(), s)
        }
        StorageBackend::GoogleDrive => {
            let gd = cfg
                .sync
                .gdrive
                .to_gdrive_config()
                .ok_or_else(|| anyhow::anyhow!("Chưa đăng nhập Google Drive trong Cài đặt"))?;
            let s = AnyBlobStore::GoogleDrive(GoogleDriveBlobStore::new(gd)?);
            (s.clone(), s)
        }
        StorageBackend::Local => (
            AnyBlobStore::Local(LocalDirBlobStore::new(data_dir.join("vault_hot"))?),
            AnyBlobStore::Local(LocalDirBlobStore::new(data_dir.join("vault_cold"))?),
        ),
    };
    let summary =
        import_folder_two_tier(&folder, &store, &hot, &cold, &key, &opts, &mut progress_cb).await?;

    println!("\n=== KẾT QUẢ GOM MEDIA ===");
    println!("Tổng file đã quét     : {}", summary.files_scanned);
    println!("Bỏ qua (Resume)       : {}", summary.resumed_skipped);
    println!("File duy nhất đã lưu  : {}", summary.unique_uploaded);
    println!("Thumbnail Hot đã lưu  : {}", summary.thumbs_uploaded);
    println!("File trùng đã bỏ qua  : {}", summary.duplicates_skipped);
    println!(
        "Tổng dung lượng gốc   : {:.2} MB",
        summary.total_input_bytes as f64 / (1024.0 * 1024.0)
    );
    println!(
        "Tiết kiệm do lọc trùng: {:.2} MB",
        summary.deduplicated_saved_bytes as f64 / (1024.0 * 1024.0)
    );
    if summary.images_compressed > 0 {
        println!(
            "Tiết kiệm do nén WebP : {:.2} MB ({} ảnh)",
            summary.compression_saved_bytes as f64 / (1024.0 * 1024.0),
            summary.images_compressed
        );
    }
    Ok(())
}
