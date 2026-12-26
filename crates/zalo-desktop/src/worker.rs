//! Async background worker bridging the `egui` UI thread with Tokio
//! (`zalo-proto`, `zalo-store`, `zalo-sync`, `secure_store`, `config`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{mpsc as std_mpsc, Arc};
use std::time::{Duration, Instant};

use tokio::sync::{broadcast, mpsc as tokio_mpsc, Semaphore};
use zalo_proto::{
    chat, group, history, media, qr, session as zalo_session, socket, FileDoneEvent, LinkStatus,
    MentionSpec, PollInfo, QuoteRef, Session, SessionStatus, StickerInfo, WsClientCmd, WsCursorMap,
};
use zalo_store::{
    decode_rgba, generate_webp_thumbnail, CacheStats, LruMediaCache, MediaBlobMeta, MessageRecord,
    MessageStore, RecentEcardItem, RecentMediaItem, StarredMessageItem, StoreStats, ThreadRecord,
};
use zalo_sync::{
    run_loopback_pkce_flow, AnyBlobStore, GoogleDriveBlobStore, LocalDirBlobStore, OAuthProvider,
    OneDriveBlobStore, S3CompatibleStore, SyncEngine, VaultKey,
};

use crate::config::{AppConfig, StorageBackend};
use crate::emoji;
use crate::phone_sync::{PhoneSyncManager, PhoneSyncProgress};
use crate::secure_store;
use crate::updater::{self, UpdateInfo};
use crate::wallpaper;

const KV_WS_CURSORS: &str = "ws_cursors_v1";
const MAX_CONCURRENT_DOWNLOADS: usize = 3;
/// Generous cap for explicit user-initiated Open/Save clicks (videos / large documents).
const EXPLICIT_DOWNLOAD_MAX_BYTES: usize = 250 * 1024 * 1024;

#[derive(Debug, Clone)]
pub enum UiCommand {
    RequestQr,
    ReLoginQr,
    CheckSession,
    RefreshDirectory,
    SelectThread(String),
    MarkThreadRead(String),
    MarkThreadUnread(String),
    LoadContacts,
    SetMessageStarred {
        msg_id: String,
        starred: bool,
    },
    SetThreadPinned {
        thread_id: String,
        pinned: bool,
    },
    SetThreadMuted {
        thread_id: String,
        muted: bool,
    },
    LoadThreadMedia(String),
    LoadOlderHistory {
        thread_id: String,
        is_group: bool,
        current_limit: usize,
    },
    RequestEmojiPng(String),
    SearchStickers(String),
    SendSticker {
        thread_id: String,
        is_group: bool,
        sticker: StickerInfo,
        thumb_hash: Option<String>,
    },
    LoadPollDetail(i64),
    VotePoll {
        poll_id: i64,
        option_ids: Vec<i64>,
    },
    CreatePoll {
        group_id: String,
        question: String,
        options: Vec<String>,
        allow_multi: bool,
    },
    SearchMessages(String),
    SendMessage {
        local_id: String,
        thread_id: String,
        is_group: bool,
        text: String,
        mentions: Vec<MentionSpec>,
    },
    SendTyping {
        thread_id: String,
        is_group: bool,
    },
    SendReplyMessage {
        local_id: String,
        thread_id: String,
        is_group: bool,
        text: String,
        quote: QuoteRef,
        mentions: Vec<MentionSpec>,
    },
    SendReaction {
        thread_id: String,
        is_group: bool,
        msg_id: String,
        cli_msg_id: Option<String>,
        reaction_key: String,
    },
    UndoMessage {
        thread_id: String,
        is_group: bool,
        msg_id: String,
        cli_msg_id: Option<String>,
    },
    DeleteMessageForMe {
        thread_id: String,
        is_group: bool,
        msg: Box<MessageRecord>,
    },
    PinMessage {
        thread_id: String,
        is_group: bool,
        msg: Box<MessageRecord>,
    },
    EditMessage {
        thread_id: String,
        is_group: bool,
        old_msg_id: String,
        old_cli_msg_id: Option<String>,
        new_text: String,
    },
    CopyImageToClipboard {
        media_hash: Option<String>,
        fallback_url: Option<String>,
    },
    ForwardMessage {
        target_thread_id: String,
        target_is_group: bool,
        msg: Box<MessageRecord>,
    },
    SendImage {
        thread_id: String,
        is_group: bool,
        bytes: Vec<u8>,
        filename: String,
        width: u32,
        height: u32,
    },
    SendFile {
        thread_id: String,
        is_group: bool,
        path: PathBuf,
    },
    RequestThumbnail(String),
    RequestAvatar {
        id: String,
        url: String,
    },
    RequestFullImage {
        media_hash: Option<String>,
        fallback_url: Option<String>,
    },
    SaveAttachmentToPath {
        media_hash: Option<String>,
        fallback_url: Option<String>,
        dest_path: PathBuf,
    },
    OpenAttachment {
        media_hash: Option<String>,
        fallback_url: Option<String>,
        filename: String,
    },
    UnlockVault {
        passphrase: String,
        remember_dpapi: bool,
    },
    LockVault,
    ForgetSavedVaultPassphrase,
    SyncNow,
    SaveConfig(Box<AppConfig>),
    ConnectCloudOAuth {
        provider: OAuthProvider,
        client_id: String,
        client_secret: String,
        root_folder: String,
    },
    ApplyCloudOAuthResult {
        provider: OAuthProvider,
        client_id: String,
        client_secret: String,
        root_folder: String,
        refresh_token: String,
        account_label: String,
    },
    DisconnectCloudOAuth(OAuthProvider),
    TestCloudStorage,
    StartPhoneSync {
        max_conversations: usize,
    },
    StartSingleThreadPhoneSync {
        thread_id: String,
        is_group: bool,
        name: String,
    },
    CancelPhoneSync,
    ApplySenderRepair {
        global_to_local: HashMap<String, String>,
        uid_to_name: HashMap<String, String>,
    },
    CheckForUpdates,
    InstallUpdate(UpdateInfo),
    LoadDashboardStats,
    QueryPeerOnline(String),
    ImportWallpaper {
        source_path: PathBuf,
        blur: f32,
    },
    ReloadWallpaper {
        filename: String,
        blur: f32,
    },
    ClearWallpaper {
        filename: String,
    },
    Logout,
}

#[derive(Debug, Clone)]
pub struct StickerPreview {
    pub info: StickerInfo,
    pub thumb_hash: Option<String>,
}

#[derive(Debug, Clone)]
pub struct GroupMember {
    pub uid: String,
    pub name: String,
    pub avatar: Option<String>,
}

#[derive(Debug, Clone)]
pub enum WorkerEvent {
    ConfigLoaded(Box<AppConfig>),
    StatusBanner(String),
    Error(String),
    QrReady {
        width: usize,
        modules: Vec<bool>,
        status_text: String,
    },
    LoggedIn {
        display_name: String,
        uid: String,
        send2me_id: String,
    },
    LoggedOut,
    WsStatus(LinkStatus),
    ThreadsLoaded(Vec<ThreadRecord>),
    MessagesLoaded {
        thread_id: String,
        messages: Vec<MessageRecord>,
    },
    ThreadCloudLoading {
        thread_id: String,
        loading: bool,
    },
    ThreadMediaLoaded {
        thread_id: String,
        items: Vec<MessageRecord>,
    },
    GroupMembersLoaded {
        thread_id: String,
        members: Vec<GroupMember>,
    },
    MessageSendAck {
        local_id: String,
        success: bool,
    },
    SearchResults(Vec<MessageRecord>),
    StatsUpdated {
        store: StoreStats,
        cache: CacheStats,
    },
    VaultStateChanged {
        unlocked: bool,
    },
    ThumbnailDecoded {
        thumb_hash: String,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
    AvatarDecoded {
        id: String,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
    AvatarFailed(String),
    ContactsLoaded(Vec<ThreadRecord>),
    StarredMessagesLoaded(Vec<StarredMessageItem>),
    FullImageDecoded {
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
    EmojiPngDecoded {
        codepoint: String,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
    StickersFound(Vec<StickerPreview>),
    PollLoaded(PollInfo),
    PinnedBanner {
        thread_id: String,
        sender: String,
        preview: String,
    },
    IncomingNotification {
        title: String,
        body: String,
        thread_id: String,
        total_unread: i64,
    },
    AutoSyncCompleted {
        pushed: usize,
        pulled: usize,
        media_archived: usize,
        ts_ms: i64,
    },
    UpdateCheckResult(Result<Option<UpdateInfo>, String>),
    UpdateReadyToRestart(String),
    CloudStorageStatus(String),
    PhoneSyncUpdated(PhoneSyncProgress),
    TypingUpdated {
        thread_id: String,
        sender_name: String,
        is_typing: bool,
    },
    OwnProfileUpdated {
        display_name: String,
        avatar_url: Option<String>,
    },
    PeerOnlineStatus {
        thread_id: String,
        is_online: bool,
        label: String,
    },
    DashboardStatsLoaded {
        top_threads: Vec<(String, String, bool, i64, i64)>,
        vault_uploaded_media: i64,
        vault_pending_media: i64,
        vault_uploaded_bytes: i64,
        vault_pending_bytes: i64,
        today_messages: i64,
        daily_counts_7d: Vec<(String, i64)>,
        recent_files: Vec<RecentMediaItem>,
        today_birthdays: Vec<(String, String, Option<String>)>,
        recent_ecards: Vec<RecentEcardItem>,
    },
    WallpaperLoaded {
        filename: String,
        blur_tenths: i32,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
        ambient_width: u32,
        ambient_height: u32,
        ambient_rgba: Vec<u8>,
        disk_bytes: u64,
        saved_width: u32,
        saved_height: u32,
        status_note: Option<String>,
    },
    WallpaperLoadFailed(String),
    WallpaperCleared,
}

enum BgTaskResult {
    DirectorySynced {
        auth_rejected_code: Option<i64>,
        status: Option<String>,
        error: Option<String>,
    },
    CloudHistoryFetched {
        thread_id: String,
        is_group: bool,
        messages: Vec<zalo_proto::ChatMessage>,
        is_auto: bool,
        next_limit: usize,
        err: Option<String>,
    },
    VaultSyncFinished {
        pushed: usize,
        pulled: usize,
        media_archived: usize,
        err: Option<String>,
        is_manual: bool,
    },
    MediaDrainFinished {
        uploaded: usize,
    },
    VaultDerived {
        result: Result<VaultKey, String>,
        is_auto: bool,
        save_passphrase: Option<String>,
    },
    GroupMembersFetched {
        thread_id: String,
        members: Vec<GroupMember>,
    },
}

struct DownloadedMediaJob {
    msg_id: String,
    thread_id: String,
    media_url: String,
    thumb_only: bool,
    filename: String,
    raw_bytes: Option<Vec<u8>>,
    thumb_webp: Option<Vec<u8>>,
}

pub struct WorkerHandle {
    pub cmd_tx: tokio_mpsc::UnboundedSender<UiCommand>,
    pub evt_rx: std_mpsc::Receiver<WorkerEvent>,
}

pub fn spawn_worker(data_dir: PathBuf, repaint_ctx: egui::Context) -> WorkerHandle {
    let (cmd_tx, mut cmd_rx) = tokio_mpsc::unbounded_channel::<UiCommand>();
    let cmd_tx_self = cmd_tx.clone();
    let (evt_tx, evt_rx) = std_mpsc::channel::<WorkerEvent>();

    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
        rt.block_on(async move {
            let emit = |ev: WorkerEvent| {
                let _ = evt_tx.send(ev);
                repaint_ctx.request_repaint();
            };

            let mut config = AppConfig::load_from_dir(&data_dir);
            emit(WorkerEvent::ConfigLoaded(Box::new(config.clone())));

            let store = match MessageStore::open(&data_dir.join("messages.db")) {
                Ok(s) => s,
                Err(e) => {
                    emit(WorkerEvent::Error(format!("Không mở được SQLite: {e}")));
                    return;
                }
            };
            let mut cache =
                match LruMediaCache::new(data_dir.join("media_cache"), config.max_cache_bytes()) {
                    Ok(c) => c,
                    Err(e) => {
                        emit(WorkerEvent::Error(format!("Không tạo được cache: {e}")));
                        return;
                    }
                };

            let mut session = Session::new().expect("init session");
            let emoji_http = reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .build()
                .unwrap_or_default();
            let mut ws_rx: Option<tokio_mpsc::UnboundedReceiver<zalo_proto::WsEvent>> = None;
            let mut cursor_rx: Option<tokio_mpsc::UnboundedReceiver<zalo_proto::CursorUpdate>> =
                None;
            let mut file_done_tx: Option<broadcast::Sender<FileDoneEvent>> = None;
            let mut ws_cmd_tx: Option<tokio_mpsc::UnboundedSender<WsClientCmd>> = None;
            let mut ws_cursors: WsCursorMap = store
                .get_kv(KV_WS_CURSORS)
                .ok()
                .flatten()
                .map(|s| history::deserialize_cursors(&s))
                .unwrap_or_default();

            let mut active_thread: Option<String> = None;
            let mut active_limit: usize = 200;
            let mut vault_key: Option<VaultKey> = None;
            let mut phone_sync = PhoneSyncManager::default();

            let (dl_done_tx, mut dl_done_rx) = tokio_mpsc::unbounded_channel::<DownloadedMediaJob>();
            let (bg_tx, mut bg_rx) = tokio_mpsc::unbounded_channel::<BgTaskResult>();
            let dl_sem = Arc::new(Semaphore::new(MAX_CONCURRENT_DOWNLOADS));
            let mut in_flight_downloads: HashSet<String> = HashSet::new();
            let mut directory_sync_running = false;
            let mut vault_sync_running = false;
            let mut cloud_fetch_in_flight: HashSet<String> = HashSet::new();
            let mut auto_fetched_threads: HashSet<String> = HashSet::new();
            let mut fetched_group_members: HashSet<String> = HashSet::new();
            let mut last_seen_sent: HashMap<String, String> = HashMap::new();

            // Auto-unlock E2EE Vault in a background thread if user saved DPAPI-sealed passphrase
            if config.sync.auto_unlock_vault && !config.sync.saved_vault_passphrase.trim().is_empty()
            {
                let saved_pass = config.sync.saved_vault_passphrase.clone();
                let bg_c = bg_tx.clone();
                std::thread::spawn(move || {
                    let result = VaultKey::derive_from_passphrase(&saved_pass, b"zalorust-vault-v1")
                        .map_err(|e| e.to_string());
                    let _ = bg_c.send(BgTaskResult::VaultDerived {
                        result,
                        is_auto: true,
                        save_passphrase: None,
                    });
                });
            }

            if secure_store::load_session_secure(&mut session, &data_dir).unwrap_or(false)
                && session.is_logged_in()
            {
                let info = session.login.clone().unwrap_or_default();
                emit(WorkerEvent::LoggedIn {
                    display_name: if info.display_name.is_empty() {
                        info.uin.clone()
                    } else {
                        info.display_name.clone()
                    },
                    uid: info.uin.clone(),
                    send2me_id: info.send2me_id.clone(),
                });
                let (rx, crx, fd_tx, wcmd_tx) = start_ws_session(
                    session.clone(),
                    ws_cursors.clone(),
                    evt_tx.clone(),
                    repaint_ctx.clone(),
                );
                ws_rx = Some(rx);
                cursor_rx = Some(crx);
                file_done_tx = Some(fd_tx);
                ws_cmd_tx = Some(wcmd_tx);

                // Background lightweight session probe + fetch real own display name & avatar photo
                let probe_sess = session.clone();
                let probe_tx = evt_tx.clone();
                let probe_ctx = repaint_ctx.clone();
                tokio::spawn(async move {
                    match chat::get_my_profile(&probe_sess).await {
                        Ok((name, avatar_url)) if !name.is_empty() || avatar_url.is_some() => {
                            let _ = probe_tx.send(WorkerEvent::OwnProfileUpdated {
                                display_name: name,
                                avatar_url,
                            });
                            probe_ctx.request_repaint();
                        }
                        _ => {
                            if probe_sess.check_session_status().await == SessionStatus::Expired {
                                let _ = probe_tx.send(WorkerEvent::WsStatus(
                                    LinkStatus::AuthRejected { code: 600 },
                                ));
                                probe_ctx.request_repaint();
                            }
                        }
                    }
                });

                // If local thread directory is empty or My Documents has not been populated yet,
                // run directory sync asynchronously in the background so UI stays instant.
                let need_initial_sync = store.list_threads(1).map(|v| v.is_empty()).unwrap_or(true)
                    || (!info.send2me_id.is_empty()
                        && store
                            .get_thread_by_id(&info.send2me_id)
                            .ok()
                            .flatten()
                            .map(|t| t.last_ts_ms == 0)
                            .unwrap_or(true));
                if need_initial_sync && !directory_sync_running {
                    directory_sync_running = true;
                    spawn_directory_sync(
                        session.clone(),
                        data_dir.join("messages.db"),
                        bg_tx.clone(),
                        evt_tx.clone(),
                        repaint_ctx.clone(),
                    );
                }

                // Instant zero-network SQLite repair (<50ms): align all 1-1 sent messages to RIGHT
                // and fill any unnamed numeric group senders from known local directory names.
                let known_dir_names: HashMap<String, String> = store
                    .list_threads(2000)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|t| (t.id, t.name))
                    .collect();
                let _ = store.repair_synced_senders(
                    &info.uin,
                    &HashMap::new(),
                    &known_dir_names,
                );

                // Only spawn background network repair if unresolved global sender IDs
                // (e.g. `SN0VA6...`) actually exist in SQLite — avoids redundant startup scans!
                let unresolved_globals =
                    store.list_unresolved_global_senders(400).unwrap_or_default();
                if !unresolved_globals.is_empty() {
                    spawn_background_sender_repair(
                        session.clone(),
                        unresolved_globals,
                        known_dir_names,
                        cmd_tx_self.clone(),
                    );
                }
            }

            if let Ok(threads) = list_threads_with_cloud(&store, &session) {
                emit(WorkerEvent::ThreadsLoaded(threads));
            }
            if let Ok(contacts) = store.list_all_contacts(5000) {
                emit(WorkerEvent::ContactsLoaded(contacts));
            }
            if let Ok(starred) = store.list_starred_messages(50) {
                emit(WorkerEvent::StarredMessagesLoaded(starred));
            }
            emit_stats(&store, &cache, &emit);

            // Kick off any pending media downloads saved from previous session
            if session.is_logged_in() && config.cache.auto_download_images {
                if let Ok(pending_dl) = store.pending_media_downloads(60) {
                    for m in pending_dl {
                        maybe_schedule_download(
                            &session,
                            &config,
                            &m,
                            &mut in_flight_downloads,
                            &dl_sem,
                            &dl_done_tx,
                        );
                    }
                }
            }

            let mut archive_ticker = tokio::time::interval(Duration::from_secs(5));
            archive_ticker.tick().await;
            let mut last_auto_sync = Instant::now();
            let mut last_update_check = Instant::now();
            let mut last_typing_sent_map: HashMap<String, Instant> = HashMap::new();
            let mut auto_update_triggered_version: Option<String> = None;

            // Non-blocking startup update check when configured
            if config.desktop.auto_check_updates
                && !config.desktop.update_manifest_url.trim().is_empty()
            {
                let url = config.desktop.update_manifest_url.clone();
                let auto_install = config.desktop.auto_install_updates;
                let tx_clone = evt_tx.clone();
                let cmd_clone = cmd_tx_self.clone();
                let ctx_clone = repaint_ctx.clone();
                tokio::spawn(async move {
                    let res = updater::check_for_update(&url)
                        .await
                        .map_err(|e| e.to_string());
                    if let Ok(Some(ref info)) = res {
                        if auto_install {
                            let _ = cmd_clone.send(UiCommand::InstallUpdate(info.clone()));
                        }
                    }
                    let _ = tx_clone.send(WorkerEvent::UpdateCheckResult(res));
                    ctx_clone.request_repaint();
                });
            }

            loop {
                tokio::select! {
                    biased;

                    Some(cmd) = cmd_rx.recv() => {
                        match cmd {
                            UiCommand::ReLoginQr => {
                                ws_rx = None;
                                cursor_rx = None;
                                file_done_tx = None;
                                ws_cmd_tx = None;
                                secure_store::delete_session_secure(&data_dir);
                                session = Session::new().expect("reset session");
                                emit(WorkerEvent::LoggedOut);
                                emit(WorkerEvent::StatusBanner(
                                    "Đang tạo mã QR mới để đăng nhập lại (lịch sử tin nhắn vẫn giữ nguyên)...".into(),
                                ));
                                let _ = cmd_tx_self.send(UiCommand::RequestQr);
                            }
                            UiCommand::CheckSession => {
                                emit(WorkerEvent::StatusBanner(
                                    "Đang kiểm tra trạng thái phiên Zalo...".into(),
                                ));
                                match session.check_session_status().await {
                                    SessionStatus::Valid => {
                                        if ws_rx.is_none() && session.is_logged_in() {
                                            let (rx, crx, fd_tx, wcmd_tx) = start_ws_session(
                                                session.clone(),
                                                ws_cursors.clone(),
                                                evt_tx.clone(),
                                                repaint_ctx.clone(),
                                            );
                                            ws_rx = Some(rx);
                                            cursor_rx = Some(crx);
                                            file_done_tx = Some(fd_tx);
                                            ws_cmd_tx = Some(wcmd_tx);
                                        }
                                        emit(WorkerEvent::StatusBanner(
                                            "Phiên Zalo vẫn hợp lệ — đang kết nối lại WebSocket.".into(),
                                        ));
                                    }
                                    SessionStatus::Expired => {
                                        ws_rx = None;
                                        cursor_rx = None;
                                        file_done_tx = None;
                                        ws_cmd_tx = None;
                                        emit(WorkerEvent::WsStatus(LinkStatus::AuthRejected {
                                            code: 600,
                                        }));
                                    }
                                    SessionStatus::Unreachable => {
                                        emit(WorkerEvent::Error(
                                            "Không kết nối được tới máy chủ Zalo (kiểm tra mạng Internet).".into(),
                                        ));
                                    }
                                }
                            }
                            UiCommand::RequestQr => {
                                emit(WorkerEvent::StatusBanner("Đang lấy mã QR từ máy chủ Zalo...".into()));
                                match qr::request_qr(&session, "vi").await {
                                    Ok(ticket) => {
                                        if let Ok((width, modules)) = ticket.to_matrix() {
                                            emit(WorkerEvent::QrReady {
                                                width,
                                                modules,
                                                status_text: "Quét mã QR bằng Zalo trên điện thoại...".into(),
                                            });
                                        }
                                        match qr::wait_for_scan(&session, &ticket).await {
                                            Ok(scanned_name) => {
                                                let msg = match scanned_name {
                                                    Some(n) => format!("Đã quét ({n})! Bấm 'Đăng nhập' trên điện thoại..."),
                                                    None => "Đã quét mã QR! Bấm 'Đăng nhập' trên điện thoại...".into(),
                                                };
                                                emit(WorkerEvent::StatusBanner(msg));
                                                match qr::confirm_and_bootstrap(&mut session, &ticket).await {
                                                    Ok(()) => {
                                                        if let Err(e) = secure_store::save_session_secure(&session, &data_dir) {
                                                            emit(WorkerEvent::Error(format!("Cảnh báo lưu DPAPI session: {e}")));
                                                        }
                                                        let info = session.login.clone().unwrap_or_default();
                                                        emit(WorkerEvent::LoggedIn {
                                                            display_name: if info.display_name.is_empty() {
                                                                info.uin.clone()
                                                            } else {
                                                                info.display_name.clone()
                                                            },
                                                            uid: info.uin.clone(),
                                                            send2me_id: info.send2me_id.clone(),
                                                        });
                                                        let (rx, crx, fd_tx, wcmd_tx) = start_ws_session(
                                                            session.clone(),
                                                            ws_cursors.clone(),
                                                            evt_tx.clone(),
                                                            repaint_ctx.clone(),
                                                        );
                                                        ws_rx = Some(rx);
                                                        cursor_rx = Some(crx);
                                                        file_done_tx = Some(fd_tx);
                                                        ws_cmd_tx = Some(wcmd_tx);
                                                        let prof_sess = session.clone();
                                                        let prof_tx = evt_tx.clone();
                                                        let prof_ctx = repaint_ctx.clone();
                                                        tokio::spawn(async move {
                                                            if let Ok((name, avatar_url)) =
                                                                chat::get_my_profile(&prof_sess).await
                                                            {
                                                                if !name.is_empty() || avatar_url.is_some() {
                                                                    let _ = prof_tx.send(
                                                                        WorkerEvent::OwnProfileUpdated {
                                                                            display_name: name,
                                                                            avatar_url,
                                                                        },
                                                                    );
                                                                    prof_ctx.request_repaint();
                                                                }
                                                            }
                                                        });
                                                        if !directory_sync_running {
                                                            directory_sync_running = true;
                                                            spawn_directory_sync(
                                                                session.clone(),
                                                                data_dir.join("messages.db"),
                                                                bg_tx.clone(),
                                                                evt_tx.clone(),
                                                                repaint_ctx.clone(),
                                                            );
                                                        }
                                                        emit_stats(&store, &cache, &emit);
                                                    }
                                                    Err(e) => emit(WorkerEvent::Error(format!("Xác nhận đăng nhập thất bại: {e}"))),
                                                }
                                            }
                                            Err(e) => emit(WorkerEvent::Error(format!("Chờ quét QR thất bại: {e}"))),
                                        }
                                    }
                                    Err(e) => emit(WorkerEvent::Error(format!("Không lấy được mã QR: {e}"))),
                                }
                            }
                            UiCommand::RefreshDirectory => {
                                if directory_sync_running {
                                    emit(WorkerEvent::StatusBanner(
                                        "Đang đồng bộ danh bạ ở nền...".into(),
                                    ));
                                } else {
                                    directory_sync_running = true;
                                    spawn_directory_sync(
                                        session.clone(),
                                        data_dir.join("messages.db"),
                                        bg_tx.clone(),
                                        evt_tx.clone(),
                                        repaint_ctx.clone(),
                                    );
                                }
                            }
                            UiCommand::SelectThread(tid) => {
                                active_thread = Some(tid.clone());
                                active_limit = 200;
                                let _ = store.mark_thread_read(&tid);
                                // Fast O(1) lookup by primary key instead of scanning 2000 threads
                                let thread_meta = store.get_thread_by_id(&tid).ok().flatten();
                                let is_group_tid =
                                    thread_meta.as_ref().map(|t| t.is_group).unwrap_or(false);
                                let is_cloud_self = send2me_id_of(&session)
                                    .map(|s| s == tid)
                                    .unwrap_or(false);

                                let mut local_is_empty = false;
                                match store.get_messages(&tid, active_limit) {
                                    Ok(msgs) => {
                                        local_is_empty = msgs.is_empty();
                                        if !is_cloud_self {
                                            spawn_send_seen_if_needed(
                                                &session,
                                                &tid,
                                                is_group_tid,
                                                &msgs,
                                                &mut last_seen_sent,
                                            );
                                        }
                                        if session.is_logged_in() && config.cache.auto_download_images {
                                            for m in &msgs {
                                                if (m.media_hash.is_none() && m.media_url.is_some())
                                                    || (m.thumb_hash.is_none() && m.media_thumb_url.is_some())
                                                {
                                                    maybe_schedule_download(
                                                        &session,
                                                        &config,
                                                        m,
                                                        &mut in_flight_downloads,
                                                        &dl_sem,
                                                        &dl_done_tx,
                                                    );
                                                }
                                            }
                                        }
                                        emit(WorkerEvent::MessagesLoaded {
                                            thread_id: tid.clone(),
                                            messages: msgs,
                                        });
                                    }
                                    Err(e) => {
                                        emit(WorkerEvent::MessagesLoaded {
                                            thread_id: tid.clone(),
                                            messages: Vec::new(),
                                        });
                                        emit(WorkerEvent::Error(format!(
                                            "Không đọc được lịch sử cuộc trò chuyện: {e}"
                                        )));
                                    }
                                }
                                if let Ok(threads) = list_threads_with_cloud(&store, &session) {
                                    emit(WorkerEvent::ThreadsLoaded(threads));
                                }
                                emit_stats(&store, &cache, &emit);

                                // Auto-fetch 1 recent cloud page in background if group or My Documents has 0 local msgs
                                if local_is_empty
                                    && (is_group_tid || is_cloud_self)
                                    && session.is_logged_in()
                                    && !auto_fetched_threads.contains(&tid)
                                    && !cloud_fetch_in_flight.contains(&tid)
                                {
                                    auto_fetched_threads.insert(tid.clone());
                                    cloud_fetch_in_flight.insert(tid.clone());
                                    emit(WorkerEvent::ThreadCloudLoading {
                                        thread_id: tid.clone(),
                                        loading: true,
                                    });
                                    let sess_c = session.clone();
                                    let tid_c = tid.clone();
                                    let bg_c = bg_tx.clone();
                                    let lim_c = active_limit;
                                    tokio::spawn(async move {
                                        let page_res = match history::fetch_cloud_messages_page(
                                            &sess_c,
                                            &tid_c,
                                            None,
                                            false,
                                            50,
                                        )
                                        .await
                                        {
                                            Ok(p) if p.messages.is_empty() && p.is_old => {
                                                history::fetch_cloud_messages_page(
                                                    &sess_c,
                                                    &tid_c,
                                                    p.next_cursor.as_deref(),
                                                    true,
                                                    50,
                                                )
                                                .await
                                            }
                                            other => other,
                                        };
                                        let (messages, err) = match page_res {
                                            Ok(p) => (p.messages, None),
                                            Err(e) => (Vec::new(), Some(e.to_string())),
                                        };
                                        let _ = bg_c.send(BgTaskResult::CloudHistoryFetched {
                                            thread_id: tid_c,
                                            is_group: is_group_tid,
                                            messages,
                                            is_auto: true,
                                            next_limit: lim_c,
                                            err,
                                        });
                                    });
                                }

                                // Instant local recent senders + one-shot background group member fetch for `@mention`
                                if is_group_tid {
                                    if let Ok(local_senders) = store.list_group_recent_senders(&tid, 80) {
                                        let members: Vec<GroupMember> = local_senders
                                            .into_iter()
                                            .map(|(uid, name, avatar)| GroupMember { uid, name, avatar })
                                            .collect();
                                        if !members.is_empty() {
                                            emit(WorkerEvent::GroupMembersLoaded {
                                                thread_id: tid.clone(),
                                                members,
                                            });
                                        }
                                    }
                                    if session.is_logged_in() && fetched_group_members.insert(tid.clone()) {
                                        spawn_group_members_fetch(
                                            session.clone(),
                                            tid.clone(),
                                            data_dir.join("messages.db"),
                                            bg_tx.clone(),
                                        );
                                    }
                                }

                                // Non-blocking peer online/last-active probe for 1-1 chats
                                if !is_group_tid
                                    && !is_cloud_self
                                    && session.is_logged_in()
                                    && tid != session.own_uid()
                                {
                                    let sess_clone = session.clone();
                                    let tid_clone = tid.clone();
                                    let tx_clone = evt_tx.clone();
                                    let ctx_clone = repaint_ctx.clone();
                                    tokio::spawn(async move {
                                        if let Ok((is_online, label)) =
                                            chat::get_user_online_status(&sess_clone, &tid_clone).await
                                        {
                                            let _ = tx_clone.send(WorkerEvent::PeerOnlineStatus {
                                                thread_id: tid_clone,
                                                is_online,
                                                label,
                                            });
                                            ctx_clone.request_repaint();
                                        }
                                    });
                                }
                            }
                            UiCommand::MarkThreadRead(tid) => {
                                let _ = store.mark_thread_read(&tid);
                                let is_grp = store
                                    .get_thread_by_id(&tid)
                                    .ok()
                                    .flatten()
                                    .map(|t| t.is_group)
                                    .unwrap_or(false);
                                let is_cloud_self = send2me_id_of(&session)
                                    .map(|s| s == tid)
                                    .unwrap_or(false);
                                if !is_cloud_self {
                                    if let Ok(recent_msgs) = store.get_messages(&tid, 20) {
                                        spawn_send_seen_if_needed(
                                            &session,
                                            &tid,
                                            is_grp,
                                            &recent_msgs,
                                            &mut last_seen_sent,
                                        );
                                    }
                                }
                                if let Ok(threads) = list_threads_with_cloud(&store, &session) {
                                    emit(WorkerEvent::ThreadsLoaded(threads));
                                }
                                emit_stats(&store, &cache, &emit);
                            }
                            UiCommand::MarkThreadUnread(tid) => {
                                let _ = store.mark_thread_unread(&tid);
                                if let Ok(threads) = list_threads_with_cloud(&store, &session) {
                                    emit(WorkerEvent::ThreadsLoaded(threads));
                                }
                                emit_stats(&store, &cache, &emit);
                            }
                            UiCommand::LoadContacts => {
                                if let Ok(contacts) = store.list_all_contacts(5000) {
                                    emit(WorkerEvent::ContactsLoaded(contacts));
                                }
                            }
                            UiCommand::SetMessageStarred { msg_id, starred } => {
                                let _ = store.set_message_starred(&msg_id, starred);
                                if let Ok(starred_list) = store.list_starred_messages(50) {
                                    emit(WorkerEvent::StarredMessagesLoaded(starred_list));
                                }
                                emit(WorkerEvent::StatusBanner(if starred {
                                    "⭐ Đã lưu tin nhắn vào danh sách Việc cần làm trên Dashboard.".into()
                                } else {
                                    "Đã bỏ lưu khỏi danh sách Việc cần làm.".into()
                                }));
                            }
                            UiCommand::SetThreadPinned { thread_id, pinned } => {
                                let _ = store.set_thread_pinned(&thread_id, pinned);
                                if let Ok(threads) = list_threads_with_cloud(&store, &session) {
                                    emit(WorkerEvent::ThreadsLoaded(threads));
                                }
                            }
                            UiCommand::SetThreadMuted { thread_id, muted } => {
                                let _ = store.set_thread_muted(&thread_id, muted);
                                if let Ok(threads) = list_threads_with_cloud(&store, &session) {
                                    emit(WorkerEvent::ThreadsLoaded(threads));
                                }
                            }
                            UiCommand::LoadThreadMedia(tid) => {
                                if let Ok(items) = store.list_thread_media(&tid, 120) {
                                    emit(WorkerEvent::ThreadMediaLoaded {
                                        thread_id: tid,
                                        items,
                                    });
                                }
                            }
                            UiCommand::LoadOlderHistory {
                                thread_id,
                                is_group,
                                current_limit,
                            } => {
                                let next_limit = current_limit.saturating_add(200).min(5000);
                                active_limit = next_limit;
                                let is_cloud_self = send2me_id_of(&session)
                                    .map(|s| s == thread_id)
                                    .unwrap_or(false);

                                // Immediately serve any additional local SQLite messages first
                                if let Ok(list) = store.get_messages(&thread_id, next_limit) {
                                    emit(WorkerEvent::MessagesLoaded {
                                        thread_id: thread_id.clone(),
                                        messages: list,
                                    });
                                }
                                if let Some(ref tx) = ws_cmd_tx {
                                    let _ = tx.send(WsClientCmd::PullOlder { is_group });
                                }

                                // Non-blocking background cloud fetch for Groups & My Documents
                                if (is_group || is_cloud_self) && session.is_logged_in() {
                                    if !cloud_fetch_in_flight.contains(&thread_id) {
                                        cloud_fetch_in_flight.insert(thread_id.clone());
                                        emit(WorkerEvent::ThreadCloudLoading {
                                            thread_id: thread_id.clone(),
                                            loading: true,
                                        });
                                        let oldest_id = store
                                            .oldest_message_in_thread(&thread_id)
                                            .ok()
                                            .flatten()
                                            .map(|(id, _)| id);
                                        let has_numeric_oldest = oldest_id
                                            .as_deref()
                                            .map(|s| {
                                                !s.is_empty()
                                                    && s.bytes().all(|b| b.is_ascii_digit())
                                            })
                                            .unwrap_or(false);
                                        let sess_c = session.clone();
                                        let tid_c = thread_id.clone();
                                        let bg_c = bg_tx.clone();
                                        tokio::spawn(async move {
                                            let page_res = if has_numeric_oldest {
                                                history::fetch_cloud_messages_page(
                                                    &sess_c,
                                                    &tid_c,
                                                    oldest_id.as_deref(),
                                                    true,
                                                    50,
                                                )
                                                .await
                                            } else {
                                                match history::fetch_cloud_messages_page(
                                                    &sess_c,
                                                    &tid_c,
                                                    None,
                                                    false,
                                                    50,
                                                )
                                                .await
                                                {
                                                    Ok(p) if p.messages.is_empty() && p.is_old => {
                                                        history::fetch_cloud_messages_page(
                                                            &sess_c,
                                                            &tid_c,
                                                            p.next_cursor.as_deref(),
                                                            true,
                                                            50,
                                                        )
                                                        .await
                                                    }
                                                    other => other,
                                                }
                                            };
                                            let (messages, err) = match page_res {
                                                Ok(p) => (p.messages, None),
                                                Err(e) => (Vec::new(), Some(e.to_string())),
                                            };
                                            let _ = bg_c.send(BgTaskResult::CloudHistoryFetched {
                                                thread_id: tid_c,
                                                is_group,
                                                messages,
                                                is_auto: false,
                                                next_limit,
                                                err,
                                            });
                                        });
                                    }
                                } else {
                                    emit(WorkerEvent::StatusBanner(
                                        "Đã nạp thêm tin cục bộ & gửi lệnh kéo tin cũ qua WebSocket.".into(),
                                    ));
                                }
                            }
                            UiCommand::RequestEmojiPng(codepoint) => {
                                let http_clone = emoji_http.clone();
                                let dir_clone = data_dir.clone();
                                let sem_clone = Arc::clone(&dl_sem);
                                let tx_clone = evt_tx.clone();
                                let ctx_clone = repaint_ctx.clone();
                                tokio::spawn(async move {
                                    let Ok(_permit) = sem_clone.acquire_owned().await else {
                                        return;
                                    };
                                    if let Ok((w, h, rgba)) =
                                        emoji::fetch_twemoji_rgba(&http_clone, &dir_clone, &codepoint)
                                            .await
                                    {
                                        let _ = tx_clone.send(WorkerEvent::EmojiPngDecoded {
                                            codepoint,
                                            width: w,
                                            height: h,
                                            rgba,
                                        });
                                        ctx_clone.request_repaint();
                                    }
                                });
                            }
                            UiCommand::SearchStickers(keyword) => {
                                let sess_clone = session.clone();
                                let http_clone = emoji_http.clone();
                                let cache_clone = cache.clone();
                                let tx_clone = evt_tx.clone();
                                let ctx_clone = repaint_ctx.clone();
                                tokio::spawn(async move {
                                    let (stickers, fallback_note) =
                                        match chat::search_stickers(&sess_clone, &keyword, 20).await
                                        {
                                            Ok(list) if !list.is_empty() => (list, None),
                                            Ok(_) => (
                                                chat::builtin_onion_stickers(),
                                                Some(format!(
                                                    "Không có sticker khớp '{keyword}', hiển thị bộ Củ Hành mặc định."
                                                )),
                                            ),
                                            Err(e) => (
                                                chat::builtin_onion_stickers(),
                                                Some(format!(
                                                    "Gợi ý sticker tạm gián đoạn ({e}), hiển thị bộ Củ Hành có sẵn."
                                                )),
                                            ),
                                        };
                                    if let Some(note) = fallback_note {
                                        let _ = tx_clone.send(WorkerEvent::StatusBanner(note));
                                    }

                                    let mut items = Vec::with_capacity(stickers.len());
                                    for st in stickers {
                                        let mut thumb_hash = None;
                                        let raw_opt = match http_clone.get(&st.url).send().await {
                                            Ok(r) if r.status().is_success() => {
                                                r.bytes().await.ok().map(|b| b.to_vec())
                                            }
                                            _ => sess_clone
                                                .download_trusted_bytes(&st.url, 2 * 1024 * 1024)
                                                .await
                                                .ok(),
                                        };
                                        if let Some(raw) = raw_opt {
                                            let webp_opt = tokio::task::spawn_blocking(move || {
                                                generate_webp_thumbnail(&raw, 128, 85.0)
                                            })
                                            .await
                                            .ok()
                                            .and_then(Result::ok)
                                            .map(|g| g.webp_bytes);
                                            if let Some(wb) = webp_opt {
                                                if let Ok(th) = cache_clone.put_thumb_bytes(&wb) {
                                                    if let Ok((w, h, rgba)) = decode_rgba(&wb) {
                                                        let _ = tx_clone.send(
                                                            WorkerEvent::ThumbnailDecoded {
                                                                thumb_hash: th.clone(),
                                                                width: w,
                                                                height: h,
                                                                rgba,
                                                            },
                                                        );
                                                    }
                                                    thumb_hash = Some(th);
                                                }
                                            }
                                        }
                                        items.push(StickerPreview {
                                            info: st,
                                            thumb_hash,
                                        });
                                    }
                                    let _ = tx_clone.send(WorkerEvent::StickersFound(items));
                                    ctx_clone.request_repaint();
                                });
                            }
                            UiCommand::SendSticker {
                                thread_id,
                                is_group,
                                sticker,
                                thumb_hash,
                            } => {
                                match chat::send_sticker(
                                    &session,
                                    &thread_id,
                                    is_group,
                                    sticker.id,
                                    sticker.cat_id,
                                    sticker.sticker_type,
                                )
                                .await
                                {
                                    Ok(resp) => {
                                        let now = chrono::Utc::now().timestamp_millis();
                                        let server_id = chat::extract_sent_msg_id(&resp)
                                            .unwrap_or_else(|| format!("local_stk_{now}"));
                                        let rec = MessageRecord {
                                            msg_id: server_id,
                                            cli_msg_id: Some(now.to_string()),
                                            thread_id: thread_id.clone(),
                                            sender_id: session.own_uid(),
                                            sender_name: "Bạn".into(),
                                            is_self: true,
                                            content: "[Sticker]".into(),
                                            msg_type: "chat.sticker".into(),
                                            media_hash: None,
                                            media_url: Some(format!(
                                                "sticker://{}/{}",
                                                sticker.id, sticker.cat_id
                                            )),
                                            media_thumb_url: Some(sticker.url),
                                            thumb_hash,
                                            media_filename: Some(format!("sticker_{}.webp", sticker.id)),
                                            media_size_bytes: None,
                                            reactions_json: None,
                                            is_recalled: false,
                                            ts_ms: now,
                                            synced_remote: false,
                                        };
                                        let _ = store.insert_message_with_options(&rec, is_group, false);
                                        refresh_active_ui(&store, &cache, &thread_id, active_limit, &emit);
                                    }
                                    Err(e) => {
                                        handle_api_error("Gửi sticker thất bại", &e, &mut ws_rx, &mut cursor_rx, &mut file_done_tx, &mut ws_cmd_tx, &emit);
                                    }
                                }
                            }
                            UiCommand::LoadPollDetail(poll_id) => {
                                let sess_clone = session.clone();
                                let tx_clone = evt_tx.clone();
                                let ctx_clone = repaint_ctx.clone();
                                tokio::spawn(async move {
                                    if let Ok(info) = group::get_poll_detail(&sess_clone, poll_id).await {
                                        let _ = tx_clone.send(WorkerEvent::PollLoaded(info));
                                        ctx_clone.request_repaint();
                                    }
                                });
                            }
                            UiCommand::VotePoll {
                                poll_id,
                                option_ids,
                            } => {
                                let sess_clone = session.clone();
                                let tx_clone = evt_tx.clone();
                                let ctx_clone = repaint_ctx.clone();
                                tokio::spawn(async move {
                                    match group::vote_poll(&sess_clone, poll_id, &option_ids).await {
                                        Ok(_) => {
                                            if let Ok(info) =
                                                group::get_poll_detail(&sess_clone, poll_id).await
                                            {
                                                let _ = tx_clone.send(WorkerEvent::PollLoaded(info));
                                            }
                                            let _ = tx_clone.send(WorkerEvent::StatusBanner(
                                                "Đã gửi bình chọn của bạn!".into(),
                                            ));
                                        }
                                        Err(e) => {
                                            let _ = tx_clone.send(WorkerEvent::Error(format!(
                                                "Bình chọn thất bại: {e}"
                                            )));
                                        }
                                    }
                                    ctx_clone.request_repaint();
                                });
                            }
                            UiCommand::CreatePoll {
                                group_id,
                                question,
                                options,
                                allow_multi,
                            } => {
                                match group::create_poll(
                                    &session,
                                    &group_id,
                                    &question,
                                    &options,
                                    allow_multi,
                                )
                                .await
                                {
                                    Ok(info) => {
                                        let now = chrono::Utc::now().timestamp_millis();
                                        let poll_url = if info.poll_id > 0 {
                                            Some(format!("poll://{}", info.poll_id))
                                        } else {
                                            None
                                        };
                                        let rec = MessageRecord {
                                            msg_id: format!("local_poll_{now}"),
                                            cli_msg_id: Some(format!("local_poll_{now}")),
                                            thread_id: group_id.clone(),
                                            sender_id: session.own_uid(),
                                            sender_name: "Bạn".into(),
                                            is_self: true,
                                            content: format!("📊 Bình chọn: {question}"),
                                            msg_type: "group.poll".into(),
                                            media_hash: None,
                                            media_url: poll_url,
                                            media_thumb_url: None,
                                            thumb_hash: None,
                                            media_filename: None,
                                            media_size_bytes: None,
                                            reactions_json: None,
                                            is_recalled: false,
                                            ts_ms: now,
                                            synced_remote: false,
                                        };
                                        let _ = store.insert_message_with_options(&rec, true, false);
                                        if info.poll_id > 0 {
                                            emit(WorkerEvent::PollLoaded(info));
                                        }
                                        emit(WorkerEvent::StatusBanner("Đã tạo bình chọn nhóm!".into()));
                                        refresh_active_ui(&store, &cache, &group_id, active_limit, &emit);
                                    }
                                    Err(e) => {
                                        emit(WorkerEvent::Error(format!("Tạo bình chọn thất bại: {e}")));
                                    }
                                }
                            }
                            UiCommand::SearchMessages(q) => {
                                match store.search_messages(&q, 50) {
                                    Ok(hits) => emit(WorkerEvent::SearchResults(hits)),
                                    Err(e) => emit(WorkerEvent::Error(format!("Lỗi tìm kiếm: {e}"))),
                                }
                            }
                            UiCommand::SendMessage { local_id, thread_id, is_group, text, mentions } => {
                                let res = if is_group {
                                    if mentions.is_empty() {
                                        chat::send_group_message(&session, &thread_id, &text).await
                                    } else {
                                        chat::send_group_message_with_mentions(
                                            &session,
                                            &thread_id,
                                            &text,
                                            &mentions,
                                        )
                                        .await
                                    }
                                } else {
                                    chat::send_message(&session, &thread_id, &text).await
                                };
                                match res {
                                    Ok(resp) => {
                                        let now = chrono::Utc::now().timestamp_millis();
                                        let server_id = chat::extract_sent_msg_id(&resp)
                                            .unwrap_or_else(|| local_id.clone());
                                        let rec = MessageRecord {
                                            msg_id: server_id,
                                            cli_msg_id: Some(now.to_string()),
                                            thread_id: thread_id.clone(),
                                            sender_id: session.own_uid(),
                                            sender_name: "Bạn".into(),
                                            is_self: true,
                                            content: text,
                                            msg_type: "webchat".into(),
                                            media_hash: None,
                                            media_url: None,
                                            media_thumb_url: None,
                                            thumb_hash: None,
                                            media_filename: None,
                                            media_size_bytes: None,
                                            reactions_json: None,
                                            is_recalled: false,
                                            ts_ms: now,
                                            synced_remote: false,
                                        };
                                        let _ = store.insert_message_with_options(&rec, is_group, false);
                                        emit(WorkerEvent::MessageSendAck { local_id, success: true });
                                        refresh_active_ui(&store, &cache, &thread_id, active_limit, &emit);
                                    }
                                    Err(e) => {
                                        emit(WorkerEvent::MessageSendAck { local_id, success: false });
                                        handle_api_error("Gửi tin nhắn thất bại", &e, &mut ws_rx, &mut cursor_rx, &mut file_done_tx, &mut ws_cmd_tx, &emit);
                                    }
                                }
                            }
                            UiCommand::SendReplyMessage { local_id, thread_id, is_group, text, quote, mentions } => {
                                let res = chat::send_reply_message_with_mentions(
                                    &session,
                                    &thread_id,
                                    is_group,
                                    &text,
                                    &quote,
                                    &mentions,
                                )
                                .await;
                                match res {
                                    Ok(resp) => {
                                        let now = chrono::Utc::now().timestamp_millis();
                                        let server_id = chat::extract_sent_msg_id(&resp)
                                            .unwrap_or_else(|| local_id.clone());
                                        let short_q: String = quote.text.chars().take(80).collect();
                                        let formatted = format!("↪ {}: \"{short_q}\"\n{text}", quote.sender_name);
                                        let rec = MessageRecord {
                                            msg_id: server_id,
                                            cli_msg_id: Some(now.to_string()),
                                            thread_id: thread_id.clone(),
                                            sender_id: session.own_uid(),
                                            sender_name: "Bạn".into(),
                                            is_self: true,
                                            content: formatted,
                                            msg_type: "webchat".into(),
                                            media_hash: None,
                                            media_url: None,
                                            media_thumb_url: None,
                                            thumb_hash: None,
                                            media_filename: None,
                                            media_size_bytes: None,
                                            reactions_json: None,
                                            is_recalled: false,
                                            ts_ms: now,
                                            synced_remote: false,
                                        };
                                        let _ = store.insert_message_with_options(&rec, is_group, false);
                                        emit(WorkerEvent::MessageSendAck { local_id, success: true });
                                        refresh_active_ui(&store, &cache, &thread_id, active_limit, &emit);
                                    }
                                    Err(e) => {
                                        emit(WorkerEvent::MessageSendAck { local_id, success: false });
                                        handle_api_error("Gửi trả lời thất bại", &e, &mut ws_rx, &mut cursor_rx, &mut file_done_tx, &mut ws_cmd_tx, &emit);
                                    }
                                }
                            }
                            UiCommand::SendReaction { thread_id, is_group, msg_id, cli_msg_id, reaction_key } => {
                                if let Some(kind) = zalo_proto::ZALO_REACTIONS.iter().find(|r| r.key == reaction_key) {
                                    match chat::send_reaction(&session, &thread_id, is_group, &msg_id, cli_msg_id.as_deref(), kind).await {
                                        Ok(_) => {
                                            let own_uid = session.own_uid();
                                            let _ = store.add_reaction_local(
                                                &msg_id,
                                                &reaction_key,
                                                Some(&own_uid),
                                                Some("Bạn"),
                                            );
                                            refresh_active_ui(&store, &cache, &thread_id, active_limit, &emit);
                                        }
                                        Err(e) => handle_api_error("Thả cảm xúc thất bại", &e, &mut ws_rx, &mut cursor_rx, &mut file_done_tx, &mut ws_cmd_tx, &emit),
                                    }
                                }
                            }
                            UiCommand::UndoMessage { thread_id, is_group, msg_id, cli_msg_id } => {
                                match chat::undo_message(&session, &thread_id, is_group, &msg_id, cli_msg_id.as_deref()).await {
                                    Ok(_) => {
                                        let _ = store.mark_message_recalled(&msg_id);
                                        emit(WorkerEvent::StatusBanner("Đã thu hồi tin nhắn với mọi người.".into()));
                                        refresh_active_ui(&store, &cache, &thread_id, active_limit, &emit);
                                    }
                                    Err(e) => handle_api_error("Thu hồi tin nhắn thất bại", &e, &mut ws_rx, &mut cursor_rx, &mut file_done_tx, &mut ws_cmd_tx, &emit),
                                }
                            }
                            UiCommand::DeleteMessageForMe { thread_id, is_group, msg } => {
                                let owner_id = if msg.is_self {
                                    session.own_uid()
                                } else {
                                    msg.sender_id.clone()
                                };
                                let _ = chat::delete_message_for_me(
                                    &session,
                                    &thread_id,
                                    is_group,
                                    &msg.msg_id,
                                    msg.cli_msg_id.as_deref(),
                                    &owner_id,
                                )
                                .await;
                                let _ = store.delete_message_local(&msg.msg_id);
                                emit(WorkerEvent::StatusBanner("Đã xóa tin nhắn ở phía bạn.".into()));
                                refresh_active_ui(&store, &cache, &thread_id, active_limit, &emit);
                            }
                            UiCommand::PinMessage { thread_id, is_group, msg } => {
                                match chat::pin_message(
                                    &session,
                                    &thread_id,
                                    is_group,
                                    &msg.msg_id,
                                    msg.cli_msg_id.as_deref(),
                                    &msg.sender_id,
                                    &msg.sender_name,
                                    &msg.content,
                                )
                                .await
                                {
                                    Ok(_) => {
                                        emit(WorkerEvent::PinnedBanner {
                                            thread_id,
                                            sender: msg.sender_name,
                                            preview: msg.content,
                                        });
                                        emit(WorkerEvent::StatusBanner("Đã ghim tin nhắn lên đầu cuộc trò chuyện!".into()));
                                    }
                                    Err(e) => {
                                        handle_api_error("Ghim tin nhắn thất bại", &e, &mut ws_rx, &mut cursor_rx, &mut file_done_tx, &mut ws_cmd_tx, &emit);
                                    }
                                }
                            }
                            UiCommand::EditMessage {
                                thread_id,
                                is_group,
                                old_msg_id,
                                old_cli_msg_id,
                                new_text,
                            } => {
                                // Zalo has no native edit-in-place: recall old message + send updated text.
                                if let Err(e) = chat::undo_message(
                                    &session,
                                    &thread_id,
                                    is_group,
                                    &old_msg_id,
                                    old_cli_msg_id.as_deref(),
                                )
                                .await
                                {
                                    emit(WorkerEvent::Error(format!(
                                        "Không thu hồi được tin cũ để sửa: {e}"
                                    )));
                                    continue;
                                }
                                let _ = store.mark_message_recalled(&old_msg_id);
                                let send_res = if is_group {
                                    chat::send_group_message(&session, &thread_id, &new_text).await
                                } else {
                                    chat::send_message(&session, &thread_id, &new_text).await
                                };
                                match send_res {
                                    Ok(resp) => {
                                        let now = chrono::Utc::now().timestamp_millis();
                                        let server_id = chat::extract_sent_msg_id(&resp)
                                            .unwrap_or_else(|| format!("local_edit_{now}"));
                                        let rec = MessageRecord {
                                            msg_id: server_id,
                                            cli_msg_id: Some(now.to_string()),
                                            thread_id: thread_id.clone(),
                                            sender_id: session.own_uid(),
                                            sender_name: "Bạn".into(),
                                            is_self: true,
                                            content: new_text,
                                            msg_type: "webchat".into(),
                                            media_hash: None,
                                            media_url: None,
                                            media_thumb_url: None,
                                            thumb_hash: None,
                                            media_filename: None,
                                            media_size_bytes: None,
                                            reactions_json: None,
                                            is_recalled: false,
                                            ts_ms: now,
                                            synced_remote: false,
                                        };
                                        let _ = store.insert_message_with_options(&rec, is_group, false);
                                        emit(WorkerEvent::StatusBanner(
                                            "Đã sửa tin nhắn (thu hồi bản cũ & gửi bản mới).".into(),
                                        ));
                                        refresh_active_ui(&store, &cache, &thread_id, active_limit, &emit);
                                    }
                                    Err(e) => {
                                        emit(WorkerEvent::Error(format!(
                                            "Đã thu hồi tin cũ nhưng gửi bản sửa thất bại: {e}"
                                        )));
                                    }
                                }
                            }
                            UiCommand::CopyImageToClipboard {
                                media_hash,
                                fallback_url,
                            } => {
                                let cache_clone = cache.clone();
                                let vk_clone = vault_key.clone();
                                let cfg_clone = config.clone();
                                let dir_clone = data_dir.clone();
                                let sess_clone = session.clone();
                                let tx_clone = evt_tx.clone();
                                let ctx_clone = repaint_ctx.clone();
                                tokio::spawn(async move {
                                    match resolve_original_bytes(
                                        &cache_clone,
                                        &dir_clone,
                                        &cfg_clone,
                                        &sess_clone,
                                        vk_clone,
                                        media_hash.as_deref(),
                                        fallback_url.as_deref(),
                                        EXPLICIT_DOWNLOAD_MAX_BYTES,
                                    )
                                    .await
                                    {
                                        Ok(bytes) => {
                                            let res = tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
                                                let (w, h, rgba) = decode_rgba(&bytes)?;
                                                let mut cb = arboard::Clipboard::new()?;
                                                cb.set_image(arboard::ImageData {
                                                    width: w as usize,
                                                    height: h as usize,
                                                    bytes: std::borrow::Cow::Owned(rgba),
                                                })?;
                                                Ok(())
                                            })
                                            .await;
                                            match res {
                                                Ok(Ok(())) => {
                                                    let _ = tx_clone.send(WorkerEvent::StatusBanner(
                                                        "Đã sao chép hình ảnh vào Clipboard!".into(),
                                                    ));
                                                }
                                                _ => {
                                                    let _ = tx_clone.send(WorkerEvent::Error(
                                                        "Không sao chép được hình ảnh vào Clipboard.".into(),
                                                    ));
                                                }
                                            }
                                        }
                                        Err(e) => {
                                            let _ = tx_clone.send(WorkerEvent::Error(format!(
                                                "Không tải được ảnh để sao chép: {e}"
                                            )));
                                        }
                                    }
                                    ctx_clone.request_repaint();
                                });
                            }
                            UiCommand::ForwardMessage { target_thread_id, target_is_group, msg } => {
                                emit(WorkerEvent::StatusBanner("Đang chuyển tiếp tin nhắn...".into()));
                                let is_photo = matches!(msg.msg_type.as_str(), "chat.photo" | "chat.gif" | "chat.doodle")
                                    || msg.msg_type.contains("photo");
                                let fwd_res: anyhow::Result<()> = async {
                                    if is_photo && (msg.media_hash.is_some() || msg.media_url.is_some()) {
                                        let bytes = resolve_original_bytes(
                                            &cache,
                                            &data_dir,
                                            &config,
                                            &session,
                                            vault_key.clone(),
                                            msg.media_hash.as_deref(),
                                            msg.media_url.as_deref(),
                                            EXPLICIT_DOWNLOAD_MAX_BYTES,
                                        )
                                        .await?;
                                        let (w, h, _) = decode_rgba(&bytes).unwrap_or((800, 600, Vec::new()));
                                        let fname = msg.media_filename.clone().unwrap_or_else(|| "forwarded.jpg".into());
                                        media::upload_and_send_photo(&session, &target_thread_id, target_is_group, &bytes, &fname, w, h).await?;
                                    } else if target_is_group {
                                        chat::send_group_message(&session, &target_thread_id, &msg.content).await?;
                                    } else {
                                        chat::send_message(&session, &target_thread_id, &msg.content).await?;
                                    }
                                    Ok(())
                                }.await;
                                match fwd_res {
                                    Ok(()) => emit(WorkerEvent::StatusBanner("Đã chuyển tiếp tin nhắn thành công!".into())),
                                    Err(e) => handle_api_error("Chuyển tiếp thất bại", &e, &mut ws_rx, &mut cursor_rx, &mut file_done_tx, &mut ws_cmd_tx, &emit),
                                }
                            }
                            UiCommand::SendImage { thread_id, is_group, bytes, filename, width, height } => {
                                emit(WorkerEvent::StatusBanner(format!("Đang tải ảnh '{filename}' lên Zalo...")));
                                match media::upload_and_send_photo(
                                    &session,
                                    &thread_id,
                                    is_group,
                                    &bytes,
                                    &filename,
                                    width,
                                    height,
                                )
                                .await
                                {
                                    Ok(uploaded) => {
                                        let now = chrono::Utc::now().timestamp_millis();
                                        let media_hash = cache.put_bytes(&bytes).ok();
                                        let thumb_hash = generate_webp_thumbnail(
                                            &bytes,
                                            config.cache.thumb_max_px,
                                            config.cache.thumb_webp_quality,
                                        )
                                        .ok()
                                        .and_then(|t| cache.put_thumb_bytes(&t.webp_bytes).ok());

                                        if let Some(ref mh) = media_hash {
                                            let _ = store.record_media_blob(&MediaBlobMeta {
                                                blake3_hash: mh.clone(),
                                                orig_filename: filename.clone(),
                                                mime_type: guess_mime(&filename).into(),
                                                size_bytes: bytes.len() as i64,
                                                remote_key: None,
                                                tier: "cold".into(),
                                                created_ts_ms: now,
                                                thumb_hash: thumb_hash.clone(),
                                                vault_status: "pending".into(),
                                                source_url: Some(uploaded.hd_url.clone()),
                                                retry_count: 0,
                                            });
                                        }

                                        let rec = MessageRecord {
                                            msg_id: uploaded
                                                .msg_id
                                                .clone()
                                                .unwrap_or_else(|| format!("local_img_{}", uploaded.client_id)),
                                            cli_msg_id: Some(uploaded.client_id.to_string()),
                                            thread_id: thread_id.clone(),
                                            sender_id: session.own_uid(),
                                            sender_name: "Bạn".into(),
                                            is_self: true,
                                            content: "[Hình ảnh]".into(),
                                            msg_type: "chat.photo".into(),
                                            media_hash,
                                            media_url: Some(uploaded.hd_url),
                                            media_thumb_url: Some(uploaded.thumb_url),
                                            thumb_hash,
                                            media_filename: Some(filename.clone()),
                                            media_size_bytes: Some(bytes.len() as i64),
                                            reactions_json: None,
                                            is_recalled: false,
                                            ts_ms: now,
                                            synced_remote: false,
                                        };
                                        let _ = store.insert_message_with_options(&rec, is_group, false);
                                        emit(WorkerEvent::StatusBanner(format!("Đã gửi ảnh '{filename}'.")));
                                        refresh_active_ui(&store, &cache, &thread_id, active_limit, &emit);
                                    }
                                    Err(e) => handle_api_error("Gửi ảnh thất bại", &e, &mut ws_rx, &mut cursor_rx, &mut file_done_tx, &mut ws_cmd_tx, &emit),
                                }
                            }
                            UiCommand::SendFile { thread_id, is_group, path } => {
                                let filename = path
                                    .file_name()
                                    .map(|s| s.to_string_lossy().into_owned())
                                    .unwrap_or_else(|| "file.bin".into());
                                emit(WorkerEvent::StatusBanner(format!("Đang tải tệp '{filename}' lên Zalo...")));
                                match tokio::fs::read(&path).await {
                                    Ok(bytes) => {
                                        let fd_rx = file_done_tx.as_ref().map(|tx| tx.subscribe());
                                        match media::upload_and_send_file(
                                            &session,
                                            &thread_id,
                                            is_group,
                                            &bytes,
                                            &filename,
                                            fd_rx,
                                        )
                                        .await
                                        {
                                            Ok(uploaded) => {
                                                let now = chrono::Utc::now().timestamp_millis();
                                                let media_hash = cache.put_bytes(&bytes).ok();
                                                if let Some(ref mh) = media_hash {
                                                    let _ = store.record_media_blob(&MediaBlobMeta {
                                                        blake3_hash: mh.clone(),
                                                        orig_filename: filename.clone(),
                                                        mime_type: guess_mime(&filename).into(),
                                                        size_bytes: bytes.len() as i64,
                                                        remote_key: None,
                                                        tier: "cold".into(),
                                                        created_ts_ms: now,
                                                        thumb_hash: None,
                                                        vault_status: "pending".into(),
                                                        source_url: Some(uploaded.file_url.clone()),
                                                        retry_count: 0,
                                                    });
                                                }
                                                let rec = MessageRecord {
                                                    msg_id: uploaded
                                                        .msg_id
                                                        .clone()
                                                        .unwrap_or_else(|| format!("local_file_{}", uploaded.client_id)),
                                                    cli_msg_id: Some(uploaded.client_id.to_string()),
                                                    thread_id: thread_id.clone(),
                                                    sender_id: session.own_uid(),
                                                    sender_name: "Bạn".into(),
                                                    is_self: true,
                                                    content: filename.clone(),
                                                    msg_type: "share.file".into(),
                                                    media_hash,
                                                    media_url: Some(uploaded.file_url),
                                                    media_thumb_url: None,
                                                    thumb_hash: None,
                                                    media_filename: Some(filename.clone()),
                                                    media_size_bytes: Some(bytes.len() as i64),
                                                    reactions_json: None,
                                                    is_recalled: false,
                                                    ts_ms: now,
                                                    synced_remote: false,
                                                };
                                                let _ = store.insert_message_with_options(&rec, is_group, false);
                                                emit(WorkerEvent::StatusBanner(format!("Đã gửi tệp '{filename}'.")));
                                                refresh_active_ui(&store, &cache, &thread_id, active_limit, &emit);
                                            }
                                            Err(e) => handle_api_error("Gửi tệp thất bại", &e, &mut ws_rx, &mut cursor_rx, &mut file_done_tx, &mut ws_cmd_tx, &emit),
                                        }
                                    }
                                    Err(e) => emit(WorkerEvent::Error(format!("Không đọc được tệp: {e}"))),
                                }
                            }
                            UiCommand::RequestThumbnail(thumb_hash) => {
                                let cache_clone = cache.clone();
                                let vk_clone = vault_key.clone();
                                let cfg_clone = config.clone();
                                let dir_clone = data_dir.clone();
                                let tx_clone = evt_tx.clone();
                                let ctx_clone = repaint_ctx.clone();
                                tokio::spawn(async move {
                                    let mut bytes = cache_clone.get_thumb_bytes(&thumb_hash).ok().flatten();
                                    if bytes.is_none() {
                                        if let Some(key) = vk_clone {
                                            if let Ok(Some(remote)) =
                                                fetch_vault_thumb(&dir_clone, &cfg_clone, key, &thumb_hash).await
                                            {
                                                let _ = cache_clone.put_thumb_bytes(&remote);
                                                bytes = Some(remote);
                                            }
                                        }
                                    }
                                    if let Some(raw) = bytes {
                                        if let Ok(Ok((w, h, rgba))) =
                                            tokio::task::spawn_blocking(move || decode_rgba(&raw)).await
                                        {
                                            let _ = tx_clone.send(WorkerEvent::ThumbnailDecoded {
                                                thumb_hash,
                                                width: w,
                                                height: h,
                                                rgba,
                                            });
                                            ctx_clone.request_repaint();
                                        }
                                    }
                                });
                            }
                            UiCommand::RequestAvatar { id, url } => {
                                let Some(norm_url) = chat::normalize_avatar_url(&url) else {
                                    emit(WorkerEvent::AvatarFailed(id));
                                    continue;
                                };
                                let sess_clone = session.clone();
                                let cache_clone = cache.clone();
                                let sem_clone = Arc::clone(&dl_sem);
                                let tx_clone = evt_tx.clone();
                                let ctx_clone = repaint_ctx.clone();
                                tokio::spawn(async move {
                                    let Ok(_permit) = sem_clone.acquire_owned().await else {
                                        let _ = tx_clone.send(WorkerEvent::AvatarFailed(id));
                                        return;
                                    };
                                    let key_hash = blake3::hash(norm_url.as_bytes()).to_hex().to_string();
                                    let cached = cache_clone.get_thumb_bytes(&key_hash).ok().flatten();
                                    let raw = match cached {
                                        Some(b) => Some(b),
                                        None => {
                                            match sess_clone.download_trusted_bytes(&norm_url, 2 * 1024 * 1024).await {
                                                Ok(b) => {
                                                    if let Ok(thumb) = generate_webp_thumbnail(&b, 80, 75.0) {
                                                        let path = cache_clone.path_for_thumb(&key_hash);
                                                        if let Some(parent) = path.parent() {
                                                            let _ = std::fs::create_dir_all(parent);
                                                        }
                                                        let _ = std::fs::write(&path, &thumb.webp_bytes);
                                                        Some(thumb.webp_bytes)
                                                    } else {
                                                        Some(b)
                                                    }
                                                }
                                                Err(e) => {
                                                    tracing::debug!("Avatar download failed for {id} ({norm_url}): {e}");
                                                    None
                                                }
                                            }
                                        }
                                    };
                                    let mut sent = false;
                                    if let Some(bytes) = raw {
                                        if let Ok(Ok((w, h, rgba))) =
                                            tokio::task::spawn_blocking(move || decode_rgba(&bytes)).await
                                        {
                                            let _ = tx_clone.send(WorkerEvent::AvatarDecoded {
                                                id: id.clone(),
                                                width: w,
                                                height: h,
                                                rgba,
                                            });
                                            sent = true;
                                        }
                                    }
                                    if !sent {
                                        let _ = tx_clone.send(WorkerEvent::AvatarFailed(id));
                                    }
                                    ctx_clone.request_repaint();
                                });
                            }
                            UiCommand::RequestFullImage { media_hash, fallback_url } => {
                                let cache_clone = cache.clone();
                                let vk_clone = vault_key.clone();
                                let cfg_clone = config.clone();
                                let dir_clone = data_dir.clone();
                                let sess_clone = session.clone();
                                let tx_clone = evt_tx.clone();
                                let ctx_clone = repaint_ctx.clone();
                                tokio::spawn(async move {
                                    let raw = resolve_original_bytes(
                                        &cache_clone,
                                        &dir_clone,
                                        &cfg_clone,
                                        &sess_clone,
                                        vk_clone,
                                        media_hash.as_deref(),
                                        fallback_url.as_deref(),
                                        EXPLICIT_DOWNLOAD_MAX_BYTES,
                                    )
                                    .await;
                                    match raw {
                                        Ok(bytes) => {
                                            match tokio::task::spawn_blocking(move || decode_rgba(&bytes)).await {
                                                Ok(Ok((w, h, rgba))) => {
                                                    let _ = tx_clone.send(WorkerEvent::FullImageDecoded {
                                                        width: w,
                                                        height: h,
                                                        rgba,
                                                    });
                                                }
                                                _ => {
                                                    let _ = tx_clone.send(WorkerEvent::Error("Không giải mã được ảnh gốc.".into()));
                                                }
                                            }
                                        }
                                        Err(e) => {
                                            let _ = tx_clone.send(WorkerEvent::Error(format!("Không tải được ảnh gốc: {e}")));
                                        }
                                    }
                                    ctx_clone.request_repaint();
                                });
                            }
                            UiCommand::SaveAttachmentToPath { media_hash, fallback_url, dest_path } => {
                                let cache_clone = cache.clone();
                                let vk_clone = vault_key.clone();
                                let cfg_clone = config.clone();
                                let dir_clone = data_dir.clone();
                                let sess_clone = session.clone();
                                let tx_clone = evt_tx.clone();
                                let ctx_clone = repaint_ctx.clone();
                                tokio::spawn(async move {
                                    match resolve_original_bytes(
                                        &cache_clone,
                                        &dir_clone,
                                        &cfg_clone,
                                        &sess_clone,
                                        vk_clone,
                                        media_hash.as_deref(),
                                        fallback_url.as_deref(),
                                        EXPLICIT_DOWNLOAD_MAX_BYTES,
                                    )
                                    .await
                                    {
                                        Ok(bytes) => {
                                            match tokio::fs::write(&dest_path, &bytes).await {
                                                Ok(()) => {
                                                    let _ = tx_clone.send(WorkerEvent::StatusBanner(format!(
                                                        "Đã lưu tệp tại {}",
                                                        dest_path.display()
                                                    )));
                                                }
                                                Err(e) => {
                                                    let _ = tx_clone.send(WorkerEvent::Error(format!(
                                                        "Không ghi được tệp: {e}"
                                                    )));
                                                }
                                            }
                                        }
                                        Err(e) => {
                                            let _ = tx_clone.send(WorkerEvent::Error(format!(
                                                "Không lấy được dữ liệu tệp: {e}"
                                            )));
                                        }
                                    }
                                    ctx_clone.request_repaint();
                                });
                            }
                            UiCommand::OpenAttachment { media_hash, fallback_url, filename } => {
                                let cache_clone = cache.clone();
                                let vk_clone = vault_key.clone();
                                let cfg_clone = config.clone();
                                let dir_clone = data_dir.clone();
                                let sess_clone = session.clone();
                                let tx_clone = evt_tx.clone();
                                let ctx_clone = repaint_ctx.clone();
                                tokio::spawn(async move {
                                    let _ = tx_clone.send(WorkerEvent::StatusBanner(format!("Đang tải '{filename}' để mở...")));
                                    ctx_clone.request_repaint();
                                    match resolve_original_bytes(
                                        &cache_clone,
                                        &dir_clone,
                                        &cfg_clone,
                                        &sess_clone,
                                        vk_clone,
                                        media_hash.as_deref(),
                                        fallback_url.as_deref(),
                                        EXPLICIT_DOWNLOAD_MAX_BYTES,
                                    )
                                    .await
                                    {
                                        Ok(bytes) => {
                                            let open_dir = dir_clone.join("opened_files");
                                            let _ = tokio::fs::create_dir_all(&open_dir).await;
                                            let safe_name = sanitize_filename(&filename);
                                            let target = open_dir.join(safe_name);
                                            if let Err(e) = tokio::fs::write(&target, &bytes).await {
                                                let _ = tx_clone.send(WorkerEvent::Error(format!(
                                                    "Không tạo được tệp tạm để mở: {e}"
                                                )));
                                            } else if let Err(e) = open_path_with_os(&target) {
                                                let _ = tx_clone.send(WorkerEvent::Error(format!(
                                                    "Không mở được tệp: {e}"
                                                )));
                                            }
                                        }
                                        Err(e) => {
                                            let _ = tx_clone.send(WorkerEvent::Error(format!(
                                                "Không tải được tệp để mở: {e}"
                                            )));
                                        }
                                    }
                                    ctx_clone.request_repaint();
                                });
                            }
                            UiCommand::UnlockVault {
                                passphrase,
                                remember_dpapi,
                            } => {
                                emit(WorkerEvent::StatusBanner(
                                    "Đang mở khóa E2EE Vault (Argon2id)...".into(),
                                ));
                                let bg_c = bg_tx.clone();
                                let pass_for_save = if remember_dpapi {
                                    Some(passphrase.clone())
                                } else {
                                    None
                                };
                                std::thread::spawn(move || {
                                    let result = VaultKey::derive_from_passphrase(
                                        &passphrase,
                                        b"zalorust-vault-v1",
                                    )
                                    .map_err(|e| e.to_string());
                                    let _ = bg_c.send(BgTaskResult::VaultDerived {
                                        result,
                                        is_auto: false,
                                        save_passphrase: pass_for_save,
                                    });
                                });
                            }
                            UiCommand::LockVault => {
                                vault_key = None;
                                emit(WorkerEvent::VaultStateChanged { unlocked: false });
                                emit(WorkerEvent::StatusBanner(
                                    "Đã khóa E2EE Vault (xóa khóa khỏi RAM).".into(),
                                ));
                            }
                            UiCommand::ForgetSavedVaultPassphrase => {
                                config.sync.saved_vault_passphrase.clear();
                                config.sync.auto_unlock_vault = false;
                                let _ = config.save_to_dir(&data_dir);
                                emit(WorkerEvent::ConfigLoaded(Box::new(config.clone())));
                                emit(WorkerEvent::StatusBanner(
                                    "Đã xóa mật khẩu E2EE đã lưu trong Windows DPAPI.".into(),
                                ));
                            }
                            UiCommand::SyncNow => {
                                let Some(key) = vault_key.clone() else {
                                    emit(WorkerEvent::Error("Hãy mở khóa E2EE Vault trước khi đồng bộ.".into()));
                                    continue;
                                };
                                if vault_sync_running {
                                    emit(WorkerEvent::StatusBanner("Đang đồng bộ Kho E2EE ở nền...".into()));
                                    continue;
                                }
                                vault_sync_running = true;
                                last_auto_sync = Instant::now();
                                emit(WorkerEvent::StatusBanner("Đang mã hóa E2EE & đồng bộ tin nhắn + media ở nền...".into()));
                                let dir_c = data_dir.clone();
                                let cfg_c = config.clone();
                                let bg_c = bg_tx.clone();
                                let rt_handle = tokio::runtime::Handle::current();
                                std::thread::spawn(move || {
                                    rt_handle.block_on(async move {
                                        let res = async {
                                            let bg_store = MessageStore::open(&dir_c.join("messages.db"))?;
                                            let bg_cache = LruMediaCache::new(
                                                dir_c.join("media_cache"),
                                                cfg_c.max_cache_bytes(),
                                            )?;
                                            run_full_vault_sync(&dir_c, &cfg_c, key, &bg_store, &bg_cache).await
                                        }
                                        .await;
                                        match res {
                                            Ok((pushed, pulled, media_archived)) => {
                                                let _ = bg_c.send(BgTaskResult::VaultSyncFinished {
                                                    pushed,
                                                    pulled,
                                                    media_archived,
                                                    err: None,
                                                    is_manual: true,
                                                });
                                            }
                                            Err(e) => {
                                                let _ = bg_c.send(BgTaskResult::VaultSyncFinished {
                                                    pushed: 0,
                                                    pulled: 0,
                                                    media_archived: 0,
                                                    err: Some(e.to_string()),
                                                    is_manual: true,
                                                });
                                            }
                                        }
                                    });
                                });
                            }
                            UiCommand::SendTyping {
                                thread_id,
                                is_group,
                            } => {
                                if !session.is_logged_in() {
                                    continue;
                                }
                                let is_self_cloud = session
                                    .login
                                    .as_ref()
                                    .is_some_and(|l| !l.send2me_id.is_empty() && l.send2me_id == thread_id);
                                if is_self_cloud || thread_id == session.own_uid() {
                                    continue;
                                }
                                let should_send = last_typing_sent_map
                                    .get(&thread_id)
                                    .map(|t| t.elapsed() >= Duration::from_secs(3))
                                    .unwrap_or(true);
                                if should_send {
                                    last_typing_sent_map.insert(thread_id.clone(), Instant::now());
                                    let sess_clone = session.clone();
                                    tokio::spawn(async move {
                                        let _ = chat::send_typing_indicator(
                                            &sess_clone,
                                            &thread_id,
                                            is_group,
                                        )
                                        .await;
                                    });
                                }
                            }
                            UiCommand::CheckForUpdates => {
                                let url = config.desktop.update_manifest_url.clone();
                                let tx_clone = evt_tx.clone();
                                let ctx_clone = repaint_ctx.clone();
                                tokio::spawn(async move {
                                    let res = updater::check_for_update(&url)
                                        .await
                                        .map_err(|e| e.to_string());
                                    let _ = tx_clone.send(WorkerEvent::UpdateCheckResult(res));
                                    ctx_clone.request_repaint();
                                });
                            }
                            UiCommand::InstallUpdate(info) => {
                                if auto_update_triggered_version.as_deref() == Some(info.version.as_str()) {
                                    continue;
                                }
                                auto_update_triggered_version = Some(info.version.clone());
                                let updates_dir = data_dir.join("updates");
                                let tx_clone = evt_tx.clone();
                                let ctx_clone = repaint_ctx.clone();
                                emit(WorkerEvent::StatusBanner(format!(
                                    "Đang tải bản cập nhật v{} và xác thực SHA-256...",
                                    info.version
                                )));
                                tokio::spawn(async move {
                                    match updater::download_and_verify_update(&info, &updates_dir).await {
                                        Ok(path) => {
                                            match updater::launch_silent_installer(&path) {
                                                Ok(()) => {
                                                    let _ = tx_clone.send(
                                                        WorkerEvent::UpdateReadyToRestart(format!(
                                                            "Đã xác thực SHA-256 cho v{}! Đang chạy trình cài đặt tự động...",
                                                            info.version
                                                        )),
                                                    );
                                                }
                                                Err(e) => {
                                                    let _ = tx_clone.send(WorkerEvent::Error(format!(
                                                        "Không khởi chạy được trình cài đặt: {e}"
                                                    )));
                                                }
                                            }
                                        }
                                        Err(e) => {
                                            let _ = tx_clone.send(WorkerEvent::Error(format!(
                                                "Cập nhật thất bại: {e}"
                                            )));
                                        }
                                    }
                                    ctx_clone.request_repaint();
                                });
                            }
                            UiCommand::SaveConfig(new_cfg) => {
                                let mut new_cfg = *new_cfg;
                                if new_cfg.sync.saved_vault_passphrase.is_empty()
                                    && !config.sync.saved_vault_passphrase.is_empty()
                                    && new_cfg.sync.auto_unlock_vault
                                {
                                    new_cfg.sync.saved_vault_passphrase =
                                        config.sync.saved_vault_passphrase.clone();
                                }
                                match new_cfg.save_to_dir(&data_dir) {
                                    Ok(()) => {
                                        let _ = cache.set_max_bytes(new_cfg.max_cache_bytes());
                                        config = new_cfg.clone();
                                        emit(WorkerEvent::ConfigLoaded(Box::new(new_cfg)));
                                        emit(WorkerEvent::StatusBanner(
                                            "Đã lưu config.toml (mọi khóa bí mật đã bọc Windows DPAPI).".into(),
                                        ));
                                        emit_stats(&store, &cache, &emit);
                                    }
                                    Err(e) => emit(WorkerEvent::Error(format!("Lưu config.toml thất bại: {e}"))),
                                }
                            }
                            UiCommand::ConnectCloudOAuth {
                                provider,
                                client_id,
                                client_secret,
                                root_folder,
                            } => {
                                let label = match provider {
                                    OAuthProvider::OneDrive => "OneDrive",
                                    OAuthProvider::GoogleDrive => "Google Drive",
                                };
                                emit(WorkerEvent::CloudStorageStatus(format!(
                                    "Đang mở trình duyệt đăng nhập {label} (chờ xác nhận tối đa 3 phút)..."
                                )));
                                let cmd_self = cmd_tx_self.clone();
                                let tx_clone = evt_tx.clone();
                                let ctx_clone = repaint_ctx.clone();
                                tokio::spawn(async move {
                                    let sec_opt = if client_secret.trim().is_empty() {
                                        None
                                    } else {
                                        Some(client_secret.as_str())
                                    };
                                    match run_loopback_pkce_flow(
                                        provider,
                                        &client_id,
                                        sec_opt,
                                        open_url_in_browser,
                                    )
                                    .await
                                    {
                                        Ok(tokens) => {
                                            let Some(rt) = tokens
                                                .refresh_token
                                                .filter(|s| !s.trim().is_empty())
                                            else {
                                                let _ = tx_clone.send(WorkerEvent::Error(format!(
                                                    "{label} không trả về refresh_token. Hãy thử đăng nhập lại và cấp đủ quyền."
                                                )));
                                                ctx_clone.request_repaint();
                                                return;
                                            };
                                            let folder = if root_folder.trim().is_empty() {
                                                "ZaloRust_E2EE_Vault".to_string()
                                            } else {
                                                root_folder.trim().to_string()
                                            };
                                            let account_label = match provider {
                                                OAuthProvider::OneDrive => {
                                                    let od_cfg = zalo_sync::OneDriveConfig {
                                                        client_id: client_id.trim().to_string(),
                                                        client_secret: client_secret.clone(),
                                                        refresh_token: rt.clone(),
                                                        root_folder: folder.clone(),
                                                    };
                                                    match OneDriveBlobStore::new(od_cfg) {
                                                        Ok(od) => match od.probe_drive_quota().await
                                                        {
                                                            Ok((owner, total, used)) => {
                                                                format_quota_label(
                                                                    &owner, used, total,
                                                                )
                                                            }
                                                            Err(_) => "Đã kết nối OneDrive".into(),
                                                        },
                                                        Err(_) => "Đã kết nối OneDrive".into(),
                                                    }
                                                }
                                                OAuthProvider::GoogleDrive => {
                                                    let gd_cfg = zalo_sync::GoogleDriveConfig {
                                                        client_id: client_id.trim().to_string(),
                                                        client_secret: client_secret.clone(),
                                                        refresh_token: rt.clone(),
                                                        root_folder: folder.clone(),
                                                    };
                                                    match GoogleDriveBlobStore::new(gd_cfg) {
                                                        Ok(gd) => match gd.probe_drive_quota().await
                                                        {
                                                            Ok((user, limit, used)) => {
                                                                format_quota_label(
                                                                    &user, used, limit,
                                                                )
                                                            }
                                                            Err(_) => {
                                                                "Đã kết nối Google Drive".into()
                                                            }
                                                        },
                                                        Err(_) => "Đã kết nối Google Drive".into(),
                                                    }
                                                }
                                            };
                                            let _ = cmd_self.send(UiCommand::ApplyCloudOAuthResult {
                                                provider,
                                                client_id: client_id.trim().to_string(),
                                                client_secret,
                                                root_folder: folder,
                                                refresh_token: rt,
                                                account_label,
                                            });
                                        }
                                        Err(e) => {
                                            let _ = tx_clone.send(WorkerEvent::CloudStorageStatus(
                                                format!("Lỗi kết nối {label}: {e}"),
                                            ));
                                            let _ = tx_clone.send(WorkerEvent::Error(format!(
                                                "Đăng nhập {label} thất bại: {e}"
                                            )));
                                            ctx_clone.request_repaint();
                                        }
                                    }
                                });
                            }
                            UiCommand::ApplyCloudOAuthResult {
                                provider,
                                client_id,
                                client_secret,
                                root_folder,
                                refresh_token,
                                account_label,
                            } => {
                                let label = match provider {
                                    OAuthProvider::OneDrive => "OneDrive",
                                    OAuthProvider::GoogleDrive => "Google Drive",
                                };
                                let mut updated = config.clone();
                                match provider {
                                    OAuthProvider::OneDrive => {
                                        updated.sync.backend = StorageBackend::OneDrive;
                                        updated.sync.onedrive.client_id = client_id;
                                        updated.sync.onedrive.client_secret = client_secret;
                                        updated.sync.onedrive.refresh_token = refresh_token;
                                        updated.sync.onedrive.root_folder = root_folder;
                                        updated.sync.onedrive.account_label = account_label.clone();
                                    }
                                    OAuthProvider::GoogleDrive => {
                                        updated.sync.backend = StorageBackend::GoogleDrive;
                                        updated.sync.gdrive.client_id = client_id;
                                        updated.sync.gdrive.client_secret = client_secret;
                                        updated.sync.gdrive.refresh_token = refresh_token;
                                        updated.sync.gdrive.root_folder = root_folder;
                                        updated.sync.gdrive.account_label = account_label.clone();
                                    }
                                }
                                if let Err(e) = updated.save_to_dir(&data_dir) {
                                    emit(WorkerEvent::Error(format!(
                                        "Lưu token {label} thất bại: {e}"
                                    )));
                                } else {
                                    config = updated.clone();
                                    emit(WorkerEvent::ConfigLoaded(Box::new(updated)));
                                    emit(WorkerEvent::CloudStorageStatus(format!(
                                        "✓ Kết nối {label} thành công: {account_label} (token đã bọc Windows DPAPI)."
                                    )));
                                    emit(WorkerEvent::StatusBanner(format!(
                                        "Đã kết nối {label} thành công! Mọi bản sao E2EE sẽ lưu trực tiếp lên kho của bạn."
                                    )));
                                }
                            }
                            UiCommand::DisconnectCloudOAuth(provider) => {
                                let mut updated = config.clone();
                                match provider {
                                    OAuthProvider::OneDrive => {
                                        updated.sync.onedrive.refresh_token.clear();
                                        updated.sync.onedrive.account_label.clear();
                                    }
                                    OAuthProvider::GoogleDrive => {
                                        updated.sync.gdrive.refresh_token.clear();
                                        updated.sync.gdrive.account_label.clear();
                                    }
                                }
                                let _ = updated.save_to_dir(&data_dir);
                                config = updated.clone();
                                emit(WorkerEvent::ConfigLoaded(Box::new(updated)));
                                emit(WorkerEvent::CloudStorageStatus("Đã ngắt kết nối và xóa refresh token an toàn.".into()));
                            }
                            UiCommand::TestCloudStorage => {
                                let cfg_clone = config.clone();
                                let tx_clone = evt_tx.clone();
                                let ctx_clone = repaint_ctx.clone();
                                tokio::spawn(async move {
                                    let msg = match cfg_clone.sync.effective_backend() {
                                        StorageBackend::OneDrive => {
                                            match cfg_clone.sync.onedrive.to_onedrive_config() {
                                                Some(od_cfg) => match OneDriveBlobStore::new(od_cfg) {
                                                    Ok(od) => match od.probe_drive_quota().await {
                                                        Ok((owner, total, used)) => format!(
                                                            "✓ OneDrive OK — {}",
                                                            format_quota_label(&owner, used, total)
                                                        ),
                                                        Err(e) => format!("✗ Lỗi OneDrive: {e}"),
                                                    },
                                                    Err(e) => format!("✗ Lỗi khởi tạo OneDrive: {e}"),
                                                },
                                                None => "Chưa đăng nhập OneDrive.".into(),
                                            }
                                        }
                                        StorageBackend::GoogleDrive => {
                                            match cfg_clone.sync.gdrive.to_gdrive_config() {
                                                Some(gd_cfg) => match GoogleDriveBlobStore::new(gd_cfg) {
                                                    Ok(gd) => match gd.probe_drive_quota().await {
                                                        Ok((user, limit, used)) => format!(
                                                            "✓ Google Drive OK — {}",
                                                            format_quota_label(&user, used, limit)
                                                        ),
                                                        Err(e) => format!("✗ Lỗi Google Drive: {e}"),
                                                    },
                                                    Err(e) => format!("✗ Lỗi khởi tạo Google Drive: {e}"),
                                                },
                                                None => "Chưa đăng nhập Google Drive.".into(),
                                            }
                                        }
                                        StorageBackend::S3 => {
                                            if cfg_clone.sync.hot_s3.to_s3_config().is_some()
                                                && cfg_clone.sync.cold_s3.to_s3_config().is_some()
                                            {
                                                "✓ Đã đủ cấu hình S3 Hot & Cold (hãy bấm 'Đồng bộ E2EE ngay' để kiểm tra ghi/đọc).".into()
                                            } else {
                                                "✗ Thiếu Endpoint / Bucket / Access Key / Secret Key cho S3.".into()
                                            }
                                        }
                                        StorageBackend::Local => {
                                            "✓ Đang dùng kho cục bộ (vault_hot / vault_cold).".into()
                                        }
                                    };
                                    let _ = tx_clone.send(WorkerEvent::CloudStorageStatus(msg));
                                    ctx_clone.request_repaint();
                                });
                            }
                            UiCommand::StartPhoneSync { max_conversations } => {
                                match phone_sync.start(&store, &ws_cmd_tx, max_conversations) {
                                    Ok(prog) => {
                                        emit(WorkerEvent::StatusBanner(prog.status.clone()));
                                        emit(WorkerEvent::PhoneSyncUpdated(prog));
                                    }
                                    Err(e) => {
                                        let msg = format!("Không bắt đầu được đồng bộ điện thoại: {e}");
                                        emit(WorkerEvent::Error(msg.clone()));
                                        emit(WorkerEvent::PhoneSyncUpdated(PhoneSyncProgress {
                                            running: false,
                                            progress: 0.0,
                                            discovered_convs: 0,
                                            imported_messages: 0,
                                            status: msg,
                                        }));
                                    }
                                }
                            }
                            UiCommand::StartSingleThreadPhoneSync {
                                thread_id,
                                is_group,
                                name,
                            } => {
                                match phone_sync
                                    .start_single_thread(
                                        &session,
                                        &store,
                                        &ws_cmd_tx,
                                        &thread_id,
                                        is_group,
                                        &name,
                                    )
                                    .await
                                {
                                    Ok(prog) => {
                                        emit(WorkerEvent::StatusBanner(prog.status.clone()));
                                        emit(WorkerEvent::PhoneSyncUpdated(prog));
                                    }
                                    Err(e) => {
                                        let msg = format!("Không đồng bộ được '{name}' từ iPhone: {e}");
                                        emit(WorkerEvent::Error(msg.clone()));
                                        emit(WorkerEvent::PhoneSyncUpdated(PhoneSyncProgress {
                                            running: false,
                                            progress: 0.0,
                                            discovered_convs: 0,
                                            imported_messages: 0,
                                            status: msg,
                                        }));
                                    }
                                }
                            }
                            UiCommand::CancelPhoneSync => {
                                let prog = phone_sync.cancel(&ws_cmd_tx);
                                emit(WorkerEvent::StatusBanner(prog.status.clone()));
                                emit(WorkerEvent::PhoneSyncUpdated(prog));
                            }
                            UiCommand::ApplySenderRepair {
                                global_to_local,
                                uid_to_name,
                            } => {
                                let own_uid = session.own_uid();
                                if let Ok(fixed) = store.repair_synced_senders(
                                    &own_uid,
                                    &global_to_local,
                                    &uid_to_name,
                                ) {
                                    if fixed > 0 {
                                        tracing::info!(
                                            "Auto-repaired {fixed} synced messages (left/right & sender names)"
                                        );
                                        if let Ok(threads) = store.list_threads(300) {
                                            emit(WorkerEvent::ThreadsLoaded(threads));
                                        }
                                        if let Some(ref tid) = active_thread {
                                            if let Ok(list) = store.get_messages(tid, active_limit) {
                                                emit(WorkerEvent::MessagesLoaded {
                                                    thread_id: tid.clone(),
                                                    messages: list,
                                                });
                                            }
                                        }
                                        emit_stats(&store, &cache, &emit);
                                    }
                                }
                            }
                            UiCommand::LoadDashboardStats => {
                                let top_threads = store
                                    .top_threads_by_message_count(6)
                                    .unwrap_or_default();
                                let (
                                    vault_uploaded_media,
                                    vault_pending_media,
                                    vault_uploaded_bytes,
                                    vault_pending_bytes,
                                ) = store.media_vault_breakdown().unwrap_or_default();
                                let today_naive = chrono::Local::now().date_naive();
                                let day_start_ms = |d: chrono::NaiveDate| -> i64 {
                                    d.and_hms_opt(0, 0, 0)
                                        .and_then(|dt| dt.and_local_timezone(chrono::Local).single())
                                        .map(|dt| dt.timestamp_millis())
                                        .unwrap_or(0)
                                };
                                let start_of_day_ms = day_start_ms(today_naive);
                                let today_messages = store
                                    .count_messages_since(start_of_day_ms)
                                    .unwrap_or(0);
                                let mut ranges: Vec<(String, i64, i64)> = Vec::with_capacity(7);
                                for offset in (0..7).rev() {
                                    if let Some(d) = today_naive
                                        .checked_sub_days(chrono::Days::new(offset as u64))
                                    {
                                        let next_d = d
                                            .succ_opt()
                                            .unwrap_or(d);
                                        let lbl = if offset == 0 {
                                            "H.nay".to_string()
                                        } else {
                                            d.format("%d/%m").to_string()
                                        };
                                        ranges.push((lbl, day_start_ms(d), day_start_ms(next_d)));
                                    }
                                }
                                let daily_counts_7d = store
                                    .count_messages_by_day_ranges(&ranges)
                                    .unwrap_or_default();
                                let today_md = today_naive.format("%d/%m").to_string();
                                let today_birthdays = store
                                    .list_birthdays_on_md(&today_md)
                                    .unwrap_or_default();
                                let recent_files = store
                                    .list_recent_media_files(6)
                                    .unwrap_or_default();
                                let recent_ecards = store
                                    .list_recent_ecards(4)
                                    .unwrap_or_default();
                                emit(WorkerEvent::DashboardStatsLoaded {
                                    top_threads,
                                    vault_uploaded_media,
                                    vault_pending_media,
                                    vault_uploaded_bytes,
                                    vault_pending_bytes,
                                    today_messages,
                                    daily_counts_7d,
                                    recent_files,
                                    today_birthdays,
                                    recent_ecards,
                                });
                                emit_stats(&store, &cache, &emit);
                            }
                            UiCommand::QueryPeerOnline(tid) => {
                                if session.is_logged_in() && tid != session.own_uid() {
                                    let sess_clone = session.clone();
                                    let tx_clone = evt_tx.clone();
                                    let ctx_clone = repaint_ctx.clone();
                                    tokio::spawn(async move {
                                        if let Ok((is_online, label)) =
                                            chat::get_user_online_status(&sess_clone, &tid).await
                                        {
                                            let _ = tx_clone.send(WorkerEvent::PeerOnlineStatus {
                                                thread_id: tid,
                                                is_online,
                                                label,
                                            });
                                            ctx_clone.request_repaint();
                                        }
                                    });
                                }
                            }
                            UiCommand::ImportWallpaper { source_path, blur } => {
                                let dd = data_dir.clone();
                                let tx_clone = evt_tx.clone();
                                let ctx_clone = repaint_ctx.clone();
                                let blur_tenths = (blur.clamp(0.0, 16.0) * 10.0).round() as i32;
                                tokio::task::spawn_blocking(move || {
                                    match wallpaper::import_and_compress_wallpaper(&source_path, &dd) {
                                        Ok(imported) => {
                                            match wallpaper::load_and_bake_wallpaper(
                                                &dd,
                                                &imported.filename,
                                                blur,
                                            ) {
                                                Ok(baked) => {
                                                    let note = format!(
                                                        "Đã nén ảnh nền: {} → {} WebP ({}×{} → {}×{})",
                                                        wallpaper::format_compact_bytes(imported.orig_bytes),
                                                        wallpaper::format_compact_bytes(imported.compressed_bytes),
                                                        imported.orig_width,
                                                        imported.orig_height,
                                                        imported.saved_width,
                                                        imported.saved_height,
                                                    );
                                                    let _ = tx_clone.send(WorkerEvent::WallpaperLoaded {
                                                        filename: imported.filename,
                                                        blur_tenths,
                                                        width: baked.width,
                                                        height: baked.height,
                                                        rgba: baked.rgba,
                                                        ambient_width: baked.ambient_width,
                                                        ambient_height: baked.ambient_height,
                                                        ambient_rgba: baked.ambient_rgba,
                                                        disk_bytes: baked.disk_bytes,
                                                        saved_width: baked.saved_width,
                                                        saved_height: baked.saved_height,
                                                        status_note: Some(note),
                                                    });
                                                }
                                                Err(e) => {
                                                    let _ = tx_clone.send(
                                                        WorkerEvent::WallpaperLoadFailed(format!(
                                                            "Đã nén nhưng không nạp được ảnh nền: {e}"
                                                        )),
                                                    );
                                                }
                                            }
                                        }
                                        Err(e) => {
                                            let _ = tx_clone.send(WorkerEvent::WallpaperLoadFailed(
                                                format!("{e}"),
                                            ));
                                        }
                                    }
                                    ctx_clone.request_repaint();
                                });
                            }
                            UiCommand::ReloadWallpaper { filename, blur } => {
                                let dd = data_dir.clone();
                                let tx_clone = evt_tx.clone();
                                let ctx_clone = repaint_ctx.clone();
                                let blur_tenths = (blur.clamp(0.0, 16.0) * 10.0).round() as i32;
                                tokio::task::spawn_blocking(move || {
                                    match wallpaper::load_and_bake_wallpaper(&dd, &filename, blur) {
                                        Ok(baked) => {
                                            let _ = tx_clone.send(WorkerEvent::WallpaperLoaded {
                                                filename,
                                                blur_tenths,
                                                width: baked.width,
                                                height: baked.height,
                                                rgba: baked.rgba,
                                                ambient_width: baked.ambient_width,
                                                ambient_height: baked.ambient_height,
                                                ambient_rgba: baked.ambient_rgba,
                                                disk_bytes: baked.disk_bytes,
                                                saved_width: baked.saved_width,
                                                saved_height: baked.saved_height,
                                                status_note: None,
                                            });
                                        }
                                        Err(e) => {
                                            let _ = tx_clone.send(WorkerEvent::WallpaperLoadFailed(
                                                format!("{e}"),
                                            ));
                                        }
                                    }
                                    ctx_clone.request_repaint();
                                });
                            }
                            UiCommand::ClearWallpaper { filename } => {
                                wallpaper::remove_wallpaper_file(&data_dir, &filename);
                                emit(WorkerEvent::WallpaperCleared);
                            }
                            UiCommand::Logout => {
                                ws_rx = None;
                                cursor_rx = None;
                                file_done_tx = None;
                                ws_cmd_tx = None;
                                secure_store::delete_session_secure(&data_dir);
                                session = Session::new().expect("reset session");
                                emit(WorkerEvent::LoggedOut);
                            }
                        }
                    }

                    Some(update) = async {
                        match cursor_rx.as_mut() {
                            Some(rx) => rx.recv().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        ws_cursors.insert((update.cmd, update.sub_cmd), update.last_action_id);
                        if let Ok(serialized) = history::serialize_cursors(&ws_cursors) {
                            let _ = store.set_kv(KV_WS_CURSORS, &serialized);
                        }
                    }

                    Some(job) = dl_done_rx.recv() => {
                        in_flight_downloads.remove(&job.msg_id);
                        let now = chrono::Utc::now().timestamp_millis();
                        let thumb_hash = job
                            .thumb_webp
                            .as_ref()
                            .and_then(|wb| cache.put_thumb_bytes(wb).ok());

                        if job.thumb_only {
                            if let Some(ref th) = thumb_hash {
                                let _ = store.attach_thumb_only(&job.msg_id, th);
                            }
                        } else if let Some(ref raw_bytes) = job.raw_bytes {
                            if let Ok(media_hash) = cache.put_bytes(raw_bytes) {
                                let _ = store.attach_media_to_message(
                                    &job.msg_id,
                                    &media_hash,
                                    thumb_hash.as_deref(),
                                );
                                let _ = store.record_media_blob(&MediaBlobMeta {
                                    blake3_hash: media_hash,
                                    orig_filename: job.filename.clone(),
                                    mime_type: guess_mime(&job.filename).into(),
                                    size_bytes: raw_bytes.len() as i64,
                                    remote_key: None,
                                    tier: "cold".into(),
                                    created_ts_ms: now,
                                    thumb_hash: thumb_hash.clone(),
                                    vault_status: "pending".into(),
                                    source_url: Some(job.media_url),
                                    retry_count: 0,
                                });
                            }
                        }

                        if let (Some(th), Some(wb)) = (thumb_hash, job.thumb_webp) {
                            if let Ok((w, h, rgba)) = decode_rgba(&wb) {
                                emit(WorkerEvent::ThumbnailDecoded {
                                    thumb_hash: th,
                                    width: w,
                                    height: h,
                                    rgba,
                                });
                            }
                        }
                        if active_thread.as_deref() == Some(job.thread_id.as_str()) {
                            if let Ok(list) = store.get_messages(&job.thread_id, active_limit) {
                                emit(WorkerEvent::MessagesLoaded {
                                    thread_id: job.thread_id.clone(),
                                    messages: list,
                                });
                            }
                            if let Ok(items) = store.list_thread_media(&job.thread_id, 120) {
                                emit(WorkerEvent::ThreadMediaLoaded {
                                    thread_id: job.thread_id,
                                    items,
                                });
                            }
                        }
                        emit_stats(&store, &cache, &emit);
                    }

                    Some(bg_res) = bg_rx.recv() => {
                        match bg_res {
                            BgTaskResult::DirectorySynced {
                                auth_rejected_code,
                                status,
                                error,
                            } => {
                                directory_sync_running = false;
                                if let Ok(threads) = list_threads_with_cloud(&store, &session) {
                                    emit(WorkerEvent::ThreadsLoaded(threads));
                                }
                                if let Ok(contacts) = store.list_all_contacts(5000) {
                                    emit(WorkerEvent::ContactsLoaded(contacts));
                                }
                                if let Some(code) = auth_rejected_code {
                                    emit(WorkerEvent::WsStatus(LinkStatus::AuthRejected { code }));
                                }
                                if let Some(err) = error {
                                    emit(WorkerEvent::Error(err));
                                } else if let Some(st) = status {
                                    emit(WorkerEvent::StatusBanner(st));
                                }
                                emit_stats(&store, &cache, &emit);
                            }
                            BgTaskResult::CloudHistoryFetched {
                                thread_id,
                                is_group,
                                messages,
                                is_auto,
                                next_limit,
                                err,
                            } => {
                                cloud_fetch_in_flight.remove(&thread_id);
                                emit(WorkerEvent::ThreadCloudLoading {
                                    thread_id: thread_id.clone(),
                                    loading: false,
                                });
                                let own_uid = session.own_uid();
                                let s2m = send2me_id_of(&session).unwrap_or_default();
                                let mut fetched_remote = 0usize;
                                for mut m in messages {
                                    if !is_group && !s2m.is_empty() && (m.thread_id == own_uid || m.thread_id == s2m) {
                                        m.thread_id = s2m.to_string();
                                    }
                                    let rec = chat_msg_to_record(m);
                                    if store
                                        .insert_message_with_options(&rec, is_group, false)
                                        .unwrap_or(false)
                                    {
                                        fetched_remote += 1;
                                    }
                                }
                                if active_thread.as_deref() == Some(thread_id.as_str()) {
                                    if let Ok(list) = store.get_messages(&thread_id, next_limit) {
                                        let count = list.len();
                                        if session.is_logged_in() && config.cache.auto_download_images {
                                            for m in &list {
                                                if (m.media_hash.is_none() && m.media_url.is_some())
                                                    || (m.thumb_hash.is_none() && m.media_thumb_url.is_some())
                                                {
                                                    maybe_schedule_download(
                                                        &session,
                                                        &config,
                                                        m,
                                                        &mut in_flight_downloads,
                                                        &dl_sem,
                                                        &dl_done_tx,
                                                    );
                                                }
                                            }
                                        }
                                        emit(WorkerEvent::MessagesLoaded {
                                            thread_id: thread_id.clone(),
                                            messages: list.clone(),
                                        });
                                        if is_auto && !s2m.eq(&thread_id) {
                                            spawn_send_seen_if_needed(
                                                &session,
                                                &thread_id,
                                                is_group,
                                                &list,
                                                &mut last_seen_sent,
                                            );
                                        }
                                        if !is_auto {
                                            if fetched_remote > 0 {
                                                emit(WorkerEvent::StatusBanner(format!(
                                                    "Đã kéo thêm {fetched_remote} tin lịch sử từ Zalo Cloud (đang hiển thị {count} tin)."
                                                )));
                                            } else if let Some(e) = err {
                                                emit(WorkerEvent::Error(format!(
                                                    "Không tải thêm được lịch sử từ Zalo Cloud: {e}"
                                                )));
                                            }
                                        }
                                    }
                                }
                                if fetched_remote > 0 {
                                    if let Ok(threads) = list_threads_with_cloud(&store, &session) {
                                        emit(WorkerEvent::ThreadsLoaded(threads));
                                    }
                                    emit_stats(&store, &cache, &emit);
                                }
                            }
                            BgTaskResult::VaultSyncFinished {
                                pushed,
                                pulled,
                                media_archived,
                                err,
                                is_manual,
                            } => {
                                vault_sync_running = false;
                                if let Some(e) = err {
                                    if is_manual {
                                        emit(WorkerEvent::Error(format!("Lỗi đồng bộ E2EE: {e}")));
                                    } else {
                                        tracing::warn!("Periodic E2EE auto-sync failed: {e}");
                                    }
                                } else {
                                    let now_ms = chrono::Utc::now().timestamp_millis();
                                    emit(WorkerEvent::AutoSyncCompleted {
                                        pushed,
                                        pulled,
                                        media_archived,
                                        ts_ms: now_ms,
                                    });
                                    if is_manual {
                                        emit(WorkerEvent::StatusBanner(format!(
                                            "Đồng bộ E2EE xong: đẩy {pushed} tin, kéo {pulled} tin, archive {media_archived} media."
                                        )));
                                    }
                                    if pulled > 0 || is_manual {
                                        if let Ok(threads) = list_threads_with_cloud(&store, &session) {
                                            emit(WorkerEvent::ThreadsLoaded(threads));
                                        }
                                        if pulled > 0 {
                                            if let Some(ref tid) = active_thread {
                                                if let Ok(list) = store.get_messages(tid, active_limit) {
                                                    emit(WorkerEvent::MessagesLoaded {
                                                        thread_id: tid.clone(),
                                                        messages: list,
                                                    });
                                                }
                                            }
                                        }
                                    }
                                    if pushed > 0 || pulled > 0 || media_archived > 0 || is_manual {
                                        emit_stats(&store, &cache, &emit);
                                    }
                                }
                            }
                            BgTaskResult::MediaDrainFinished { uploaded } => {
                                vault_sync_running = false;
                                if uploaded > 0 {
                                    tracing::info!("Background Vault Archiver uploaded {uploaded} E2EE blobs");
                                    emit_stats(&store, &cache, &emit);
                                }
                            }
                            BgTaskResult::VaultDerived {
                                result,
                                is_auto,
                                save_passphrase,
                            } => match result {
                                Ok(key) => {
                                    vault_key = Some(key.clone());
                                    emit(WorkerEvent::VaultStateChanged { unlocked: true });
                                    if let Some(pass) = save_passphrase {
                                        config.sync.saved_vault_passphrase = pass;
                                        config.sync.auto_unlock_vault = true;
                                        let _ = config.save_to_dir(&data_dir);
                                        emit(WorkerEvent::ConfigLoaded(Box::new(config.clone())));
                                    }
                                    if is_auto {
                                        tracing::info!(
                                            "Auto-unlocked E2EE Vault via Windows DPAPI at startup"
                                        );
                                    } else {
                                        emit(WorkerEvent::StatusBanner(
                                            "🔓 Đã mở khóa Kho E2EE. Đang kiểm tra hàng đợi sao lưu ở nền..."
                                                .into(),
                                        ));
                                    }
                                    if config.sync.auto_archive_media && !vault_sync_running {
                                        vault_sync_running = true;
                                        let dir_c = data_dir.clone();
                                        let cfg_c = config.clone();
                                        let bg_c = bg_tx.clone();
                                        let rt_handle = tokio::runtime::Handle::current();
                                        std::thread::spawn(move || {
                                            rt_handle.block_on(async move {
                                                let uploaded = async {
                                                    let bg_store = MessageStore::open(
                                                        &dir_c.join("messages.db"),
                                                    )?;
                                                    let bg_cache = LruMediaCache::new(
                                                        dir_c.join("media_cache"),
                                                        cfg_c.max_cache_bytes(),
                                                    )?;
                                                    run_media_archive_drain(
                                                        &dir_c, &cfg_c, key, &bg_store, &bg_cache,
                                                    )
                                                    .await
                                                }
                                                .await
                                                .unwrap_or(0);
                                                let _ = bg_c.send(BgTaskResult::MediaDrainFinished {
                                                    uploaded,
                                                });
                                            });
                                        });
                                    }
                                }
                                Err(e) => {
                                    if is_auto {
                                        tracing::warn!("DPAPI Vault auto-unlock failed: {e}");
                                    } else {
                                        emit(WorkerEvent::Error(format!("Lỗi tạo khóa E2EE: {e}")));
                                    }
                                }
                            },
                            BgTaskResult::GroupMembersFetched { thread_id, members } => {
                                if !members.is_empty() {
                                    emit(WorkerEvent::GroupMembersLoaded { thread_id, members });
                                }
                            }
                        }
                    }

                    Some(ev) = async {
                        match ws_rx.as_mut() {
                            Some(rx) => rx.recv().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        // Intercept real-time typing notifications (`cmd 601/602/603`)
                        let typing_evs = chat::extract_typing_events(ev.cmd, &ev.payload);
                        if !typing_evs.is_empty() {
                            let own_uid = session.own_uid();
                            let thread_names: HashMap<String, String> = store
                                .list_threads(300)
                                .unwrap_or_default()
                                .into_iter()
                                .map(|t| (t.id, t.name))
                                .collect();
                            for te in typing_evs {
                                if !te.uid.is_empty() && te.uid == own_uid {
                                    continue;
                                }
                                let sender_name = thread_names
                                    .get(&te.uid)
                                    .or_else(|| thread_names.get(&te.thread_id))
                                    .cloned()
                                    .unwrap_or_else(|| "Đối phương".into());
                                emit(WorkerEvent::TypingUpdated {
                                    thread_id: te.thread_id,
                                    sender_name,
                                    is_typing: te.is_typing,
                                });
                            }
                        }

                        // Intercept Phone Sync V2 control events (`cmd 601/603 transfer_sync2` & `cmd 590` ACK)
                        if ev.cmd == zalo_proto::socket::CMD_FILE_DONE
                            || ev.cmd == zalo_proto::socket::CMD_CTRL_PULL_CTRL
                            || ev.cmd == zalo_proto::sync_v2::CMD_SYNC_REQUEST
                        {
                            let (prog_opt, synced_new) = phone_sync
                                .handle_ws_event(&ev, &session, &store, &ws_cmd_tx)
                                .await;
                            if let Some(prog) = prog_opt {
                                let finished_now = !prog.running && prog.imported_messages > 0;
                                emit(WorkerEvent::PhoneSyncUpdated(prog));
                                if finished_now {
                                    spawn_background_sender_repair(
                                        session.clone(),
                                        store
                                            .list_unresolved_global_senders(400)
                                            .unwrap_or_default(),
                                        store
                                            .list_threads(2000)
                                            .unwrap_or_default()
                                            .into_iter()
                                            .map(|t| (t.id, t.name))
                                            .collect(),
                                        cmd_tx_self.clone(),
                                    );
                                }
                            }
                            if synced_new > 0 {
                                if let Ok(threads) = store.list_threads(300) {
                                    emit(WorkerEvent::ThreadsLoaded(threads));
                                }
                                if let Some(ref tid) = active_thread {
                                    if let Ok(list) = store.get_messages(tid, active_limit) {
                                        emit(WorkerEvent::MessagesLoaded {
                                            thread_id: tid.clone(),
                                            messages: list,
                                        });
                                    }
                                }
                                emit_stats(&store, &cache, &emit);
                            }
                        }

                        let own_uid = session.own_uid();

                        // Intercept real-time incoming reactions (`reacts` / `reactGroups` / `chat.reaction`)
                        let react_evs = chat::extract_ws_reactions(&ev, &own_uid);
                        if !react_evs.is_empty() {
                            let thread_names: HashMap<String, String> = store
                                .list_threads(500)
                                .unwrap_or_default()
                                .into_iter()
                                .map(|t| (t.id, t.name))
                                .collect();
                            let mut react_changed = false;
                            let mut touched_active = false;
                            for re in react_evs {
                                let actor_uid = if re.is_self {
                                    own_uid.clone()
                                } else {
                                    re.sender_id.clone()
                                };
                                let actor_name = if re.is_self {
                                    "Bạn".to_string()
                                } else if !re.sender_name.is_empty() {
                                    re.sender_name.clone()
                                } else if let Some(n) =
                                    store.lookup_sender_display_name(&re.sender_id)
                                {
                                    n
                                } else if let Some(n) = thread_names.get(&re.sender_id) {
                                    n.clone()
                                } else if !re.is_group {
                                    thread_names
                                        .get(&re.thread_id)
                                        .cloned()
                                        .unwrap_or_else(|| "Đối phương".into())
                                } else {
                                    String::new()
                                };
                                let preview_opt = if re.is_self || re.is_remove || actor_name.is_empty() {
                                    None
                                } else {
                                    let short_who: String = actor_name.chars().take(18).collect();
                                    Some(format!(
                                        "{short_who} đã thả {} vào tin nhắn của bạn",
                                        re.emoji
                                    ))
                                };
                                if store
                                    .apply_incoming_reaction(
                                        &re.thread_id,
                                        &re.target_msg_id,
                                        &re.target_cli_msg_id,
                                        &re.reaction_key,
                                        (!actor_uid.is_empty()).then_some(actor_uid.as_str()),
                                        (!actor_name.is_empty()).then_some(actor_name.as_str()),
                                        re.is_remove,
                                        preview_opt.as_deref(),
                                        re.ts_ms,
                                    )
                                    .unwrap_or(false)
                                {
                                    react_changed = true;
                                    if active_thread.as_deref() == Some(re.thread_id.as_str()) {
                                        touched_active = true;
                                    }
                                }
                            }
                            if react_changed {
                                if let Ok(threads) = store.list_threads(300) {
                                    emit(WorkerEvent::ThreadsLoaded(threads));
                                }
                                if touched_active {
                                    if let Some(ref tid) = active_thread {
                                        if let Ok(list) = store.get_messages(tid, active_limit) {
                                            emit(WorkerEvent::MessagesLoaded {
                                                thread_id: tid.clone(),
                                                messages: list,
                                            });
                                        }
                                    }
                                }
                            }
                        }

                        // 2-way Seen/Unread sync pushed from iPhone or other Zalo clients
                        let seen_evs = chat::extract_ws_seen_sync(&ev, &own_uid);
                        if !seen_evs.is_empty() {
                            let mut seen_changed = false;
                            for se in seen_evs {
                                match se {
                                    chat::SeenSyncEvent::MarkRead { thread_id, .. } => {
                                        if store.mark_thread_read(&thread_id).is_ok() {
                                            seen_changed = true;
                                        }
                                    }
                                    chat::SeenSyncEvent::MarkUnread { thread_id, .. } => {
                                        if active_thread.as_deref() != Some(thread_id.as_str())
                                            && store.mark_thread_unread(&thread_id).is_ok()
                                        {
                                            seen_changed = true;
                                        }
                                    }
                                }
                            }
                            if seen_changed {
                                if let Ok(threads) = list_threads_with_cloud(&store, &session) {
                                    emit(WorkerEvent::ThreadsLoaded(threads));
                                }
                                emit_stats(&store, &cache, &emit);
                            }
                        }

                        let msgs = chat::extract_ws_messages(&ev, &own_uid);
                        let s2m_id = send2me_id_of(&session).unwrap_or_default().to_string();
                        let mut changed = false;
                        let mut latest_notify: Option<(String, String, String)> = None;

                        for mut m in msgs {
                            if !m.is_group
                                && !s2m_id.is_empty()
                                && (m.thread_id == own_uid || m.thread_id == s2m_id)
                            {
                                m.thread_id = s2m_id.clone();
                            }
                            let is_group = m.is_group;
                            let is_live_push = ev.cmd == socket::CMD_PUSH_MSG_1_1
                                || ev.cmd == socket::CMD_PUSH_MSG_GROUP;
                            let viewing_this_thread =
                                active_thread.as_deref() == Some(m.thread_id.as_str());
                            let inc_unread = is_live_push && !m.is_self && !viewing_this_thread;
                            let rec = chat_msg_to_record(m);
                            if store
                                .insert_message_with_options(&rec, is_group, inc_unread)
                                .unwrap_or(false)
                            {
                                changed = true;
                                // If we replied from iPhone (`is_self`), clear any stale unread badge on Desktop!
                                if is_live_push && rec.is_self {
                                    let _ = store.mark_thread_read(&rec.thread_id);
                                }
                                // If a new message arrived while actively viewing this thread on Desktop,
                                // send `seenv2` so iPhone marks it read immediately too!
                                if is_live_push
                                    && !rec.is_self
                                    && viewing_this_thread
                                    && rec.thread_id != s2m_id
                                {
                                    spawn_send_seen_if_needed(
                                        &session,
                                        &rec.thread_id,
                                        is_group,
                                        std::slice::from_ref(&rec),
                                        &mut last_seen_sent,
                                    );
                                }
                                if config.cache.auto_download_images
                                    && (rec.media_url.is_some() || rec.media_thumb_url.is_some())
                                {
                                    maybe_schedule_download(
                                        &session,
                                        &config,
                                        &rec,
                                        &mut in_flight_downloads,
                                        &dl_sem,
                                        &dl_done_tx,
                                    );
                                }
                                if is_live_push && !rec.is_self {
                                    latest_notify = Some((
                                        rec.sender_name.clone(),
                                        rec.content.clone(),
                                        rec.thread_id.clone(),
                                    ));
                                }
                            }
                        }

                        if changed {
                            if let Ok(threads) = list_threads_with_cloud(&store, &session) {
                                emit(WorkerEvent::ThreadsLoaded(threads));
                            }
                            if let Some(ref tid) = active_thread {
                                if let Ok(list) = store.get_messages(tid, active_limit) {
                                    emit(WorkerEvent::MessagesLoaded {
                                        thread_id: tid.clone(),
                                        messages: list,
                                    });
                                }
                            }
                            emit_stats(&store, &cache, &emit);
                            if let Some((title, body, thread_id)) = latest_notify {
                                let is_muted = store.is_thread_muted(&thread_id).unwrap_or(false);
                                if !is_muted {
                                    let total_unread = store.total_unread_count().unwrap_or(0);
                                    emit(WorkerEvent::IncomingNotification {
                                        title,
                                        body,
                                        thread_id,
                                        total_unread,
                                    });
                                }
                            }
                        }
                    }

                    _ = archive_ticker.tick() => {
                        // Watchdog tick for Phone Sync V2 (auto-wakeup cmd 592 + 25s stall recovery)
                        if phone_sync.is_running() {
                            if let Some(prog) =
                                phone_sync.tick(&session, &store, &ws_cmd_tx).await
                            {
                                emit(WorkerEvent::PhoneSyncUpdated(prog));
                                if let Ok(threads) = store.list_threads(300) {
                                    emit(WorkerEvent::ThreadsLoaded(threads));
                                }
                                emit_stats(&store, &cache, &emit);
                            }
                        }

                        // Periodic background auto-update check every 2 hours
                        if config.desktop.auto_check_updates
                            && !config.desktop.update_manifest_url.trim().is_empty()
                            && last_update_check.elapsed() >= Duration::from_secs(7200)
                        {
                            last_update_check = Instant::now();
                            let url = config.desktop.update_manifest_url.clone();
                            let auto_install = config.desktop.auto_install_updates;
                            let tx_clone = evt_tx.clone();
                            let cmd_clone = cmd_tx_self.clone();
                            let ctx_clone = repaint_ctx.clone();
                            tokio::spawn(async move {
                                let res = updater::check_for_update(&url)
                                    .await
                                    .map_err(|e| e.to_string());
                                if let Ok(Some(ref info)) = res {
                                    if auto_install {
                                        let _ = cmd_clone.send(UiCommand::InstallUpdate(info.clone()));
                                    }
                                }
                                let _ = tx_clone.send(WorkerEvent::UpdateCheckResult(res));
                                ctx_clone.request_repaint();
                            });
                        }

                        let Some(key) = vault_key.clone() else {
                            continue;
                        };
                        if vault_sync_running {
                            continue;
                        }
                        let sync_interval = config.sync.auto_sync_interval_secs;
                        if sync_interval > 0
                            && last_auto_sync.elapsed() >= Duration::from_secs(sync_interval)
                        {
                            last_auto_sync = Instant::now();
                            vault_sync_running = true;
                            let dir_c = data_dir.clone();
                            let cfg_c = config.clone();
                            let bg_c = bg_tx.clone();
                            let rt_handle = tokio::runtime::Handle::current();
                            std::thread::spawn(move || {
                                rt_handle.block_on(async move {
                                    let res = async {
                                        let bg_store = MessageStore::open(&dir_c.join("messages.db"))?;
                                        let bg_cache = LruMediaCache::new(
                                            dir_c.join("media_cache"),
                                            cfg_c.max_cache_bytes(),
                                        )?;
                                        run_full_vault_sync(&dir_c, &cfg_c, key, &bg_store, &bg_cache).await
                                    }
                                    .await;
                                    match res {
                                        Ok((pushed, pulled, media_archived)) => {
                                            let _ = bg_c.send(BgTaskResult::VaultSyncFinished {
                                                pushed,
                                                pulled,
                                                media_archived,
                                                err: None,
                                                is_manual: false,
                                            });
                                        }
                                        Err(e) => {
                                            let _ = bg_c.send(BgTaskResult::VaultSyncFinished {
                                                pushed: 0,
                                                pulled: 0,
                                                media_archived: 0,
                                                err: Some(e.to_string()),
                                                is_manual: false,
                                            });
                                        }
                                    }
                                });
                            });
                        } else if config.sync.auto_archive_media {
                            vault_sync_running = true;
                            let dir_c = data_dir.clone();
                            let cfg_c = config.clone();
                            let bg_c = bg_tx.clone();
                            let rt_handle = tokio::runtime::Handle::current();
                            std::thread::spawn(move || {
                                rt_handle.block_on(async move {
                                    let uploaded = async {
                                        let bg_store = MessageStore::open(&dir_c.join("messages.db"))?;
                                        let bg_cache = LruMediaCache::new(
                                            dir_c.join("media_cache"),
                                            cfg_c.max_cache_bytes(),
                                        )?;
                                        run_media_archive_drain(&dir_c, &cfg_c, key, &bg_store, &bg_cache).await
                                    }
                                    .await
                                    .unwrap_or(0);
                                    let _ = bg_c.send(BgTaskResult::MediaDrainFinished { uploaded });
                                });
                            });
                        }
                    }
                }
            }
        });
    });

    WorkerHandle { cmd_tx, evt_rx }
}

fn spawn_background_sender_repair(
    session: Session,
    unresolved_globals: Vec<String>,
    known_names: HashMap<String, String>,
    cmd_tx: tokio_mpsc::UnboundedSender<UiCommand>,
) {
    tokio::spawn(async move {
        let mut global_to_local = HashMap::new();
        let mut uid_to_name = known_names;

        let own_uid = session.own_uid();
        if !own_uid.is_empty() {
            let (own_g2l, own_names) = zalo_proto::sync_v2::fetch_profiles_and_global_ids(
                &session,
                std::slice::from_ref(&own_uid),
            )
            .await;
            global_to_local.extend(own_g2l);
            uid_to_name.extend(own_names);
        }

        if !unresolved_globals.is_empty() {
            let decrypted =
                zalo_proto::sync_v2::decrypt_global_noise_ids(&session, &unresolved_globals).await;
            let mut missing_uids: Vec<String> = Vec::new();
            let mut seen = HashSet::new();
            for (g, local) in &decrypted {
                global_to_local.insert(g.clone(), local.clone());
                if local != &own_uid
                    && !uid_to_name.contains_key(local)
                    && local.bytes().all(|b| b.is_ascii_digit())
                    && seen.insert(local.clone())
                {
                    missing_uids.push(local.clone());
                }
            }
            if !missing_uids.is_empty() {
                let (extra_g2l, extra_names) =
                    zalo_proto::sync_v2::fetch_profiles_and_global_ids(&session, &missing_uids)
                        .await;
                global_to_local.extend(extra_g2l);
                uid_to_name.extend(extra_names);
            }
        }

        let _ = cmd_tx.send(UiCommand::ApplySenderRepair {
            global_to_local,
            uid_to_name,
        });
    });
}

#[allow(clippy::too_many_arguments)]
fn handle_api_error<F: Fn(WorkerEvent)>(
    context: &str,
    err: &anyhow::Error,
    ws_rx: &mut Option<tokio_mpsc::UnboundedReceiver<zalo_proto::WsEvent>>,
    cursor_rx: &mut Option<tokio_mpsc::UnboundedReceiver<zalo_proto::CursorUpdate>>,
    file_done_tx: &mut Option<broadcast::Sender<FileDoneEvent>>,
    ws_cmd_tx: &mut Option<tokio_mpsc::UnboundedSender<WsClientCmd>>,
    emit: &F,
) {
    if let Some(code) = zalo_session::auth_error_code(err) {
        // Stop background WS reconnect loop immediately once Zalo confirms session expiry.
        *ws_rx = None;
        *cursor_rx = None;
        *file_done_tx = None;
        *ws_cmd_tx = None;
        emit(WorkerEvent::WsStatus(LinkStatus::AuthRejected { code }));
        emit(WorkerEvent::Error(format!(
            "{context}: Phiên Zalo đã hết hạn hoặc bị đăng nhập ở nơi khác đá ra (mã {code}). Hãy bấm 'Đăng nhập lại bằng QR'."
        )));
    } else {
        emit(WorkerEvent::Error(format!("{context}: {err}")));
    }
}

fn start_ws_session(
    session: Session,
    cursors: WsCursorMap,
    evt_tx: std_mpsc::Sender<WorkerEvent>,
    repaint_ctx: egui::Context,
) -> (
    tokio_mpsc::UnboundedReceiver<zalo_proto::WsEvent>,
    tokio_mpsc::UnboundedReceiver<zalo_proto::CursorUpdate>,
    broadcast::Sender<FileDoneEvent>,
    tokio_mpsc::UnboundedSender<WsClientCmd>,
) {
    let handle = socket::spawn_with_cursors(session, cursors);
    let mut st_rx = handle.status_rx;
    tokio::spawn(async move {
        while st_rx.changed().await.is_ok() {
            let st = st_rx.borrow().clone();
            let _ = evt_tx.send(WorkerEvent::WsStatus(st));
            repaint_ctx.request_repaint();
        }
    });
    (handle.event_rx, handle.cursor_rx, handle.file_done_tx, handle.cmd_tx)
}

fn send2me_id_of(session: &Session) -> Option<&str> {
    session
        .login
        .as_ref()
        .map(|l| l.send2me_id.trim())
        .filter(|s| !s.is_empty())
}

/// Non-blocking outbound `seenv2` dispatch (deduplicated per thread + newest msg_id)
/// so reading a thread on Desktop clears the unread badge on iPhone immediately.
fn spawn_send_seen_if_needed(
    session: &Session,
    thread_id: &str,
    is_group: bool,
    msgs: &[MessageRecord],
    last_seen_sent: &mut HashMap<String, String>,
) {
    if !session.is_logged_in() || thread_id.is_empty() {
        return;
    }
    let incoming: Vec<&MessageRecord> = msgs
        .iter()
        .rev()
        .filter(|m| {
            !m.is_self
                && !m.msg_id.starts_with("local_")
                && m.msg_id.bytes().all(|b| b.is_ascii_digit())
        })
        .take(5)
        .collect();
    let chosen: Vec<&MessageRecord> = if !incoming.is_empty() {
        incoming
    } else {
        msgs.iter()
            .rev()
            .filter(|m| {
                !m.msg_id.starts_with("local_") && m.msg_id.bytes().all(|b| b.is_ascii_digit())
            })
            .take(1)
            .collect()
    };
    let Some(newest) = chosen.first() else {
        return;
    };
    if last_seen_sent.get(thread_id).map(String::as_str) == Some(newest.msg_id.as_str()) {
        return;
    }
    last_seen_sent.insert(thread_id.to_string(), newest.msg_id.clone());

    let targets: Vec<chat::SeenMsgTarget> = chosen
        .into_iter()
        .map(|m| chat::SeenMsgTarget {
            msg_id: m.msg_id.clone(),
            cli_msg_id: m
                .cli_msg_id
                .clone()
                .filter(|s| !s.is_empty() && !s.starts_with("local_"))
                .unwrap_or_else(|| m.msg_id.clone()),
            sender_id: if m.sender_id.is_empty() {
                thread_id.to_string()
            } else {
                m.sender_id.clone()
            },
            msg_type: m.msg_type.clone(),
            ts_ms: m.ts_ms,
        })
        .collect();

    let sess_c = session.clone();
    let tid_c = thread_id.to_string();
    tokio::spawn(async move {
        if let Err(e) = chat::send_seen_event(&sess_c, &tid_c, is_group, &targets).await {
            tracing::debug!("send_seen_event failed for {tid_c}: {e}");
        }
    });
}

fn list_threads_with_cloud(store: &MessageStore, session: &Session) -> anyhow::Result<Vec<ThreadRecord>> {
    store.list_threads_including(300, send2me_id_of(session))
}

fn spawn_directory_sync(
    session: Session,
    db_path: PathBuf,
    bg_tx: tokio_mpsc::UnboundedSender<BgTaskResult>,
    evt_tx: std_mpsc::Sender<WorkerEvent>,
    repaint_ctx: egui::Context,
) {
    let _ = evt_tx.send(WorkerEvent::StatusBanner(
        "Đang đồng bộ danh bạ bạn bè, nhóm & My Documents ở nền...".into(),
    ));
    repaint_ctx.request_repaint();
    let rt_handle = tokio::runtime::Handle::current();
    std::thread::spawn(move || {
        rt_handle.block_on(async move {
            let store = match MessageStore::open(&db_path) {
                Ok(s) => s,
                Err(e) => {
                    let _ = bg_tx.send(BgTaskResult::DirectorySynced {
                        auth_rejected_code: None,
                        status: None,
                        error: Some(format!("Không mở được SQLite để đồng bộ danh bạ: {e}")),
                    });
                    return;
                }
            };
            let (auth_rejected_code, status, error) = sync_directory_bg(&session, &store).await;
            let _ = bg_tx.send(BgTaskResult::DirectorySynced {
                auth_rejected_code,
                status,
                error,
            });
        });
    });
}

async fn sync_directory_bg(
    session: &Session,
    store: &MessageStore,
) -> (Option<i64>, Option<String>, Option<String>) {
    let mut friend_count = 0usize;
    let mut group_total = 0usize;
    let mut group_updated = 0usize;

    let mut sync_errors: Vec<String> = Vec::new();
    let mut auth_rejected_code: Option<i64> = None;
    match chat::get_friends(session).await {
        Ok(friends) => {
            friend_count = friends.len();
            for f in friends {
                let _ = store.upsert_thread(&ThreadRecord {
                    id: f.id,
                    name: f.name,
                    avatar: f.avatar,
                    is_group: f.is_group,
                    last_preview: f.last_preview,
                    last_ts_ms: f.last_ts_ms,
                    unread_count: 0,
                    meta_version: f.meta_version,
                    is_pinned: false,
                    is_muted: false,
                    dob_md: f.dob_md,
                });
            }
        }
        Err(e) => {
            tracing::warn!("Friend sync error: {e}");
            if let Some(code) = zalo_session::auth_error_code(&e) {
                auth_rejected_code = Some(code);
            }
            sync_errors.push(format!("Bạn bè: {e}"));
        }
    }

    let known_versions: HashMap<String, String> =
        store.get_group_versions_with_avatar().unwrap_or_default();
    match group::sync_changed_groups(session, &known_versions).await {
        Ok((total, updated)) => {
            group_total = total;
            group_updated = updated.len();
            for g in updated {
                let t = g.into_thread_info();
                let _ = store.upsert_thread(&ThreadRecord {
                    id: t.id,
                    name: t.name,
                    avatar: t.avatar,
                    is_group: true,
                    last_preview: t.last_preview,
                    last_ts_ms: t.last_ts_ms,
                    unread_count: 0,
                    meta_version: t.meta_version,
                    is_pinned: false,
                    is_muted: false,
                    dob_md: String::new(),
                });
            }
        }
        Err(e) => {
            tracing::warn!("Group sync error: {e}");
            if let Some(code) = zalo_session::auth_error_code(&e) {
                auth_rejected_code = Some(code);
            }
            sync_errors.push(format!("Nhóm: {e}"));
        }
    }

    // Best-effort recent conversations merge (soft fallback)
    if let Ok(recent) = history::get_recent_conversations(session).await {
        for r in recent {
            let _ = store.upsert_thread(&ThreadRecord {
                id: r.id,
                name: r.name,
                avatar: r.avatar,
                is_group: r.is_group,
                last_preview: r.last_preview,
                last_ts_ms: r.last_ts_ms,
                unread_count: 0,
                meta_version: r.meta_version,
                is_pinned: false,
                is_muted: false,
                dob_md: String::new(),
            });
        }
    }

    // Backfill avatars, names, and birthdays for non-friend 1-1 chats & active group members
    let own_uid = session.own_uid();
    let s2m_str = send2me_id_of(session).unwrap_or_default();
    if let Ok(missing_uids) = store.list_missing_avatar_uids(&[&own_uid, s2m_str], 80) {
        if !missing_uids.is_empty() {
            if let Ok(profiles) = chat::get_user_profiles(session, &missing_uids).await {
                for prof in profiles {
                    let _ = store.upsert_thread(&ThreadRecord {
                        id: prof.id,
                        name: prof.name,
                        avatar: prof.avatar,
                        is_group: false,
                        last_preview: String::new(),
                        last_ts_ms: 0,
                        unread_count: 0,
                        meta_version: String::new(),
                        is_pinned: false,
                        is_muted: false,
                        dob_md: prof.dob_md,
                    });
                }
            }
        }
    }

    // Always preload My Documents / Cloud của tôi (`send2me_id`) via the real `isOA=1` cloud endpoint
    // so it receives its true `last_ts_ms` and `last_preview` and never disappears below top-300!
    let mut preloaded_count = 0usize;
    if let Some(s2m) = send2me_id_of(session) {
        let _ = store.upsert_thread(&ThreadRecord {
            id: s2m.to_string(),
            name: "My Documents (Cloud của tôi)".into(),
            avatar: None,
            is_group: false,
            last_preview: String::new(),
            last_ts_ms: 0,
            unread_count: 0,
            meta_version: String::new(),
            is_pinned: false,
            is_muted: false,
            dob_md: String::new(),
        });
        if let Ok(page) = history::fetch_cloud_messages_page(session, s2m, None, false, 15).await {
            for mut m in page.messages {
                m.thread_id = s2m.to_string();
                let rec = chat_msg_to_record(m);
                if store
                    .insert_message_with_options(&rec, false, false)
                    .unwrap_or(false)
                {
                    preloaded_count += 1;
                }
            }
        }
    }

    // Preload latest messages across up to 100 active 1-1 & group threads (`get-last-msgs`)
    let s2m_str = send2me_id_of(session).unwrap_or_default();
    if let Ok(all_threads) = store.list_threads(100) {
        let pairs: Vec<(String, bool)> = all_threads
            .iter()
            .filter(|t| t.id != s2m_str)
            .map(|t| (t.id.clone(), t.is_group))
            .collect();
        if let Ok(last_msgs) = history::preload_last_messages(session, &pairs).await {
            for m in last_msgs {
                let is_grp = m.is_group;
                let rec = chat_msg_to_record(m);
                if store
                    .insert_message_with_options(&rec, is_grp, false)
                    .unwrap_or(false)
                {
                    preloaded_count += 1;
                }
            }
        }
    }

    if !sync_errors.is_empty() {
        (
            auth_rejected_code,
            None,
            Some(format!(
                "Đồng bộ có cảnh báo ({} bạn, {} nhóm): {}",
                friend_count,
                group_total,
                sync_errors.join(" | ")
            )),
        )
    } else {
        (
            auth_rejected_code,
            Some(format!(
                "Đã đồng bộ {friend_count} bạn bè, {group_total} nhóm (cập nhật {group_updated}) & nạp {preloaded_count} tin gần nhất."
            )),
            None,
        )
    }
}

fn maybe_schedule_download(
    session: &Session,
    config: &AppConfig,
    msg: &MessageRecord,
    in_flight: &mut HashSet<String>,
    sem: &Arc<Semaphore>,
    tx: &tokio_mpsc::UnboundedSender<DownloadedMediaJob>,
) {
    if in_flight.contains(&msg.msg_id) {
        return;
    }

    let is_image = matches!(msg.msg_type.as_str(), "chat.photo" | "chat.gif" | "chat.doodle")
        || msg.msg_type.contains("photo");
    let is_video = msg.msg_type == "chat.video.msg" || msg.msg_type.contains("video");
    let is_sticker = msg.msg_type == "chat.sticker";
    let is_ecard = msg.msg_type.starts_with("chat.ecard") || msg.msg_type == "chat.birthday";
    let is_file = msg.msg_type == "share.file"
        || msg.msg_type.contains("file")
        || msg.msg_type == "chat.voice";

    // Case 0: Ecard / Birthday card -> download ONLY lightweight WebP card graphic thumbnail
    if is_ecard {
        if msg.thumb_hash.is_some() {
            return;
        }
        let card_img_url = msg
            .media_thumb_url
            .clone()
            .filter(|u| u.starts_with("http"))
            .or_else(|| {
                msg.media_url.clone().filter(|u| {
                    let low = u.to_ascii_lowercase();
                    low.starts_with("http")
                        && (low.ends_with(".jpg")
                            || low.ends_with(".jpeg")
                            || low.ends_with(".png")
                            || low.ends_with(".webp")
                            || low.ends_with(".gif"))
                })
            });
        let Some(thumb_url) = card_img_url else {
            return;
        };
        in_flight.insert(msg.msg_id.clone());
        let sess = session.clone();
        let sem = Arc::clone(sem);
        let tx = tx.clone();
        let msg_id = msg.msg_id.clone();
        let thread_id = msg.thread_id.clone();
        let thumb_px = config.cache.thumb_max_px;
        let thumb_q = config.cache.thumb_webp_quality;
        tokio::spawn(async move {
            let Ok(_permit) = sem.acquire_owned().await else { return };
            let Ok(raw) = sess.download_trusted_bytes(&thumb_url, 2 * 1024 * 1024).await else {
                return;
            };
            let thumb_webp = tokio::task::spawn_blocking(move || {
                generate_webp_thumbnail(&raw, thumb_px, thumb_q)
            })
            .await
            .ok()
            .and_then(Result::ok)
            .map(|g| g.webp_bytes);
            if thumb_webp.is_some() {
                let _ = tx.send(DownloadedMediaJob {
                    msg_id,
                    thread_id,
                    media_url: thumb_url,
                    thumb_only: true,
                    filename: "ecard_thumb.webp".into(),
                    raw_bytes: None,
                    thumb_webp,
                });
            }
        });
        return;
    }

    // Case 1: Video -> download ONLY lightweight thumbnail in background (don't auto-fetch 50MB MP4!)
    if is_video {
        if msg.thumb_hash.is_some() {
            return;
        }
        let Some(thumb_url) = msg.media_thumb_url.clone() else {
            return;
        };
        in_flight.insert(msg.msg_id.clone());
        let sess = session.clone();
        let sem = Arc::clone(sem);
        let tx = tx.clone();
        let msg_id = msg.msg_id.clone();
        let thread_id = msg.thread_id.clone();
        let thumb_px = config.cache.thumb_max_px;
        let thumb_q = config.cache.thumb_webp_quality;
        tokio::spawn(async move {
            let Ok(_permit) = sem.acquire_owned().await else { return };
            let Ok(raw) = sess.download_trusted_bytes(&thumb_url, 2 * 1024 * 1024).await else {
                return;
            };
            let thumb_webp = tokio::task::spawn_blocking(move || {
                generate_webp_thumbnail(&raw, thumb_px, thumb_q)
            })
            .await
            .ok()
            .and_then(Result::ok)
            .map(|g| g.webp_bytes);
            if thumb_webp.is_some() {
                let _ = tx.send(DownloadedMediaJob {
                    msg_id,
                    thread_id,
                    media_url: thumb_url,
                    thumb_only: true,
                    filename: "video_thumb.webp".into(),
                    raw_bytes: None,
                    thumb_webp,
                });
            }
        });
        return;
    }

    // Case 2: Real Zalo Sticker (`sticker://{sid}/{cid}`) -> fetch direct Zalo WebP/GIF CDN first
    if is_sticker {
        if msg.thumb_hash.is_some() {
            return;
        }
        let Some(ref raw_url) = msg.media_url else {
            return;
        };
        let Some(rest) = raw_url.strip_prefix("sticker://") else {
            return;
        };
        let Some(sid) = rest.split('/').next().and_then(|s| s.parse::<i64>().ok()) else {
            return;
        };
        in_flight.insert(msg.msg_id.clone());
        let sess = session.clone();
        let sem = Arc::clone(sem);
        let tx = tx.clone();
        let msg_id = msg.msg_id.clone();
        let thread_id = msg.thread_id.clone();
        tokio::spawn(async move {
            let Ok(_permit) = sem.acquire_owned().await else { return };
            let cdn_url = chat::sticker_cdn_url(sid);
            let (final_url, raw) = match sess.download_trusted_bytes(&cdn_url, 2 * 1024 * 1024).await {
                Ok(b) if !b.is_empty() => (cdn_url, b),
                _ => {
                    let Ok(detail) = chat::fetch_sticker_detail(&sess, sid).await else {
                        return;
                    };
                    let Ok(b) = sess.download_trusted_bytes(&detail.url, 2 * 1024 * 1024).await else {
                        return;
                    };
                    (detail.url, b)
                }
            };
            let thumb_webp = tokio::task::spawn_blocking(move || {
                generate_webp_thumbnail(&raw, 160, 85.0)
            })
            .await
            .ok()
            .and_then(Result::ok)
            .map(|g| g.webp_bytes);
            if thumb_webp.is_some() {
                let _ = tx.send(DownloadedMediaJob {
                    msg_id,
                    thread_id,
                    media_url: final_url,
                    thumb_only: true,
                    filename: format!("sticker_{sid}.webp"),
                    raw_bytes: None,
                    thumb_webp,
                });
            }
        });
        return;
    }

    // Case 3: Photos & Files -> download original up to auto_download_max_mb + generate WebP thumb
    // For photos, automatically fall back to `media_thumb_url` if `media_url` (`hd`) fails or is absent.
    if !is_image && !is_file {
        return;
    }
    if msg.media_hash.is_some() && (!is_image || msg.thumb_hash.is_some()) {
        return;
    }
    let primary_url = msg.media_url.clone();
    let fallback_thumb_url = msg.media_thumb_url.clone();
    if primary_url.is_none() && (!is_image || fallback_thumb_url.is_none()) {
        return;
    }
    in_flight.insert(msg.msg_id.clone());

    let sess = session.clone();
    let max_bytes = config.max_download_bytes();
    let thumb_px = config.cache.thumb_max_px;
    let thumb_q = config.cache.thumb_webp_quality;
    let sem = Arc::clone(sem);
    let tx = tx.clone();
    let msg_id = msg.msg_id.clone();
    let thread_id = msg.thread_id.clone();
    let filename = msg
        .media_filename
        .clone()
        .unwrap_or_else(|| if is_image { "photo.jpg".into() } else { "attachment.bin".into() });

    tokio::spawn(async move {
        let Ok(_permit) = sem.acquire_owned().await else {
            return;
        };
        if let Some(ref url) = primary_url {
            if let Ok(raw_bytes) = sess.download_trusted_bytes(url, max_bytes).await {
                let thumb_webp = if is_image {
                    let cloned = raw_bytes.clone();
                    tokio::task::spawn_blocking(move || {
                        generate_webp_thumbnail(&cloned, thumb_px, thumb_q)
                    })
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .map(|g| g.webp_bytes)
                } else {
                    None
                };
                let _ = tx.send(DownloadedMediaJob {
                    msg_id,
                    thread_id,
                    media_url: url.clone(),
                    thumb_only: false,
                    filename,
                    raw_bytes: Some(raw_bytes),
                    thumb_webp,
                });
                return;
            }
        }
        // Fallback for photos when HD URL expired or exceeded limit: fetch lightweight Zalo thumb!
        if is_image {
            if let Some(turl) = fallback_thumb_url {
                if let Ok(raw_thumb) = sess.download_trusted_bytes(&turl, 4 * 1024 * 1024).await {
                    let cloned = raw_thumb.clone();
                    let thumb_webp = tokio::task::spawn_blocking(move || {
                        generate_webp_thumbnail(&cloned, thumb_px, thumb_q)
                    })
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .map(|g| g.webp_bytes);
                    let _ = tx.send(DownloadedMediaJob {
                        msg_id,
                        thread_id,
                        media_url: turl,
                        thumb_only: true,
                        filename,
                        raw_bytes: None,
                        thumb_webp,
                    });
                }
            }
        }
    });
}

#[allow(clippy::too_many_arguments)]
async fn resolve_original_bytes(
    cache: &LruMediaCache,
    data_dir: &Path,
    config: &AppConfig,
    session: &Session,
    vault_key: Option<VaultKey>,
    media_hash: Option<&str>,
    fallback_url: Option<&str>,
    max_download_bytes: usize,
) -> anyhow::Result<Vec<u8>> {
    if let Some(h) = media_hash {
        if let Ok(Some(local)) = cache.get_bytes(h) {
            return Ok(local);
        }
        if let Some(key) = vault_key {
            if let Ok(Some(remote)) = fetch_vault_original(data_dir, config, key, h).await {
                let _ = cache.put_bytes(&remote);
                return Ok(remote);
            }
        }
    }
    if let Some(url) = fallback_url {
        let bytes = session
            .download_trusted_bytes(url, max_download_bytes)
            .await?;
        let _ = cache.put_bytes(&bytes);
        return Ok(bytes);
    }
    anyhow::bail!("Không tìm thấy dữ liệu trong cache cục bộ, E2EE Vault hoặc link Zalo")
}

fn build_vault_stores(
    data_dir: &Path,
    config: &AppConfig,
) -> anyhow::Result<(AnyBlobStore, AnyBlobStore)> {
    match config.sync.effective_backend() {
        StorageBackend::S3 => {
            if let (Some(h_cfg), Some(c_cfg)) = (
                config.sync.hot_s3.to_s3_config(),
                config.sync.cold_s3.to_s3_config(),
            ) {
                return Ok((
                    AnyBlobStore::S3(S3CompatibleStore::new(h_cfg)?),
                    AnyBlobStore::S3(S3CompatibleStore::new(c_cfg)?),
                ));
            }
            anyhow::bail!("Thiếu cấu hình S3 Hot/Cold trong Cài đặt")
        }
        StorageBackend::OneDrive => {
            let od_cfg = config
                .sync
                .onedrive
                .to_onedrive_config()
                .ok_or_else(|| anyhow::anyhow!("Chưa đăng nhập OneDrive trong Cài đặt"))?;
            let store = AnyBlobStore::OneDrive(OneDriveBlobStore::new(od_cfg)?);
            Ok((store.clone(), store))
        }
        StorageBackend::GoogleDrive => {
            let gd_cfg = config
                .sync
                .gdrive
                .to_gdrive_config()
                .ok_or_else(|| anyhow::anyhow!("Chưa đăng nhập Google Drive trong Cài đặt"))?;
            let store = AnyBlobStore::GoogleDrive(GoogleDriveBlobStore::new(gd_cfg)?);
            Ok((store.clone(), store))
        }
        StorageBackend::Local => Ok((
            AnyBlobStore::Local(LocalDirBlobStore::new(data_dir.join("vault_hot"))?),
            AnyBlobStore::Local(LocalDirBlobStore::new(data_dir.join("vault_cold"))?),
        )),
    }
}

async fn run_media_archive_drain(
    data_dir: &Path,
    config: &AppConfig,
    key: VaultKey,
    store: &MessageStore,
    cache: &LruMediaCache,
) -> anyhow::Result<usize> {
    let (hot, cold) = build_vault_stores(data_dir, config)?;
    let engine = SyncEngine::new(key, hot, cold);
    engine.drain_pending_media_archive(store, cache, 10).await
}

async fn run_full_vault_sync(
    data_dir: &Path,
    config: &AppConfig,
    key: VaultKey,
    store: &MessageStore,
    cache: &LruMediaCache,
) -> anyhow::Result<(usize, usize, usize)> {
    let (hot, cold) = build_vault_stores(data_dir, config)?;
    let engine = SyncEngine::new(key, hot, cold);
    let pushed = engine.push_pending_messages(store).await?;
    let pulled = engine.pull_remote_messages(store).await?;
    let archived = engine.drain_pending_media_archive(store, cache, 25).await?;
    Ok((pushed, pulled, archived))
}

async fn fetch_vault_thumb(
    data_dir: &Path,
    config: &AppConfig,
    key: VaultKey,
    thumb_hash: &str,
) -> anyhow::Result<Option<Vec<u8>>> {
    let (hot, cold) = build_vault_stores(data_dir, config)?;
    let engine = SyncEngine::new(key, hot, cold);
    engine.fetch_thumbnail_blob(thumb_hash).await
}

async fn fetch_vault_original(
    data_dir: &Path,
    config: &AppConfig,
    key: VaultKey,
    media_hash: &str,
) -> anyhow::Result<Option<Vec<u8>>> {
    let (hot, cold) = build_vault_stores(data_dir, config)?;
    let engine = SyncEngine::new(key, hot, cold);
    engine.fetch_media_blob(media_hash).await
}

fn format_quota_label(account: &str, used_bytes: u64, total_bytes: u64) -> String {
    if total_bytes == 0 {
        return account.to_string();
    }
    let used_gb = used_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    let total_gb = total_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    if total_gb >= 1024.0 {
        format!("{account} ({used_gb:.1} GB / {:.2} TB)", total_gb / 1024.0)
    } else {
        format!("{account} ({used_gb:.1} GB / {total_gb:.0} GB)")
    }
}

fn open_url_in_browser(url: &str) -> anyhow::Result<()> {
    #[cfg(target_os = "windows")]
    {
        use std::ffi::OsStr;
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

        let op: Vec<u16> = OsStr::new("open").encode_wide().chain(Some(0)).collect();
        let target: Vec<u16> = OsStr::new(url).encode_wide().chain(Some(0)).collect();
        // SAFETY: Valid null-terminated UTF-16 pointers passed to Win32 ShellExecuteW.
        let res = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                op.as_ptr(),
                target.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        if (res as isize) <= 32 {
            anyhow::bail!("Không mở được trình duyệt mặc định (mã ShellExecuteW={})", res as isize);
        }
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").arg(url).spawn()?;
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open").arg(url).spawn()?;
    }
    Ok(())
}

fn chat_msg_to_record(m: zalo_proto::ChatMessage) -> MessageRecord {
    MessageRecord {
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
    }
}

fn refresh_active_ui<F: Fn(WorkerEvent)>(
    store: &MessageStore,
    cache: &LruMediaCache,
    thread_id: &str,
    limit: usize,
    emit: &F,
) {
    if let Ok(msgs) = store.get_messages(thread_id, limit) {
        emit(WorkerEvent::MessagesLoaded {
            thread_id: thread_id.to_string(),
            messages: msgs,
        });
    }
    if let Ok(items) = store.list_thread_media(thread_id, 120) {
        emit(WorkerEvent::ThreadMediaLoaded {
            thread_id: thread_id.to_string(),
            items,
        });
    }
    if let Ok(threads) = store.list_threads(300) {
        emit(WorkerEvent::ThreadsLoaded(threads));
    }
    emit_stats(store, cache, emit);
}

fn sanitize_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    if cleaned.trim().is_empty() {
        "attachment.bin".into()
    } else {
        cleaned
    }
}

fn open_path_with_os(path: &Path) -> anyhow::Result<()> {
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("cmd")
            .args(["/C", "start", "", &path.to_string_lossy()])
            .spawn()?;
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open").arg(path).spawn()?;
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open").arg(path).spawn()?;
    }
    Ok(())
}

fn emit_stats<F: Fn(WorkerEvent)>(store: &MessageStore, cache: &LruMediaCache, emit: &F) {
    if let (Ok(st), Ok(cs)) = (store.stats(), cache.stats()) {
        emit(WorkerEvent::StatsUpdated {
            store: st,
            cache: cs,
        });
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

/// Fetch real group member UIDs (`memVerList` via `/api/group/getmg-v2`), merge with local SQLite
/// contacts & recent speakers first, and batch-resolve unknown names via `getprofiles/v2`
/// (anti-ban capped to at most 80 unresolved members per group).
fn spawn_group_members_fetch(
    session: Session,
    thread_id: String,
    db_path: PathBuf,
    bg_tx: tokio_mpsc::UnboundedSender<BgTaskResult>,
) {
    tokio::spawn(async move {
        let own_uid = session.own_uid();
        let remote_uids: Vec<String> = match group::get_group_info(&session, std::slice::from_ref(&thread_id)).await {
            Ok(infos) => infos
                .into_iter()
                .find(|g| g.id == thread_id)
                .map(|g| {
                    g.member_ids
                        .into_iter()
                        .filter(|u| !u.is_empty() && u != &own_uid)
                        .collect()
                })
                .unwrap_or_default(),
            Err(e) => {
                tracing::debug!("get_group_info for mention autocomplete skipped ({thread_id}): {e}");
                Vec::new()
            }
        };

        let db_tid = thread_id.clone();
        let db_uids = remote_uids.clone();
        let (recent_senders, mut known_map) = tokio::task::spawn_blocking(move || {
            let mut recent: Vec<(String, String, Option<String>)> = Vec::new();
            let mut map: HashMap<String, (String, Option<String>)> = HashMap::new();
            if let Ok(st) = MessageStore::open(&db_path) {
                if let Ok(list) = st.list_group_recent_senders(&db_tid, 100) {
                    for (uid, name, avt) in list {
                        map.insert(uid.clone(), (name.clone(), avt.clone()));
                        recent.push((uid, name, avt));
                    }
                }
                for uid in &db_uids {
                    if map.contains_key(uid) {
                        continue;
                    }
                    if let Ok(Some(t)) = st.get_thread_by_id(uid) {
                        if !t.name.trim().is_empty() && t.name != *uid {
                            map.insert(uid.clone(), (t.name, t.avatar));
                            continue;
                        }
                    }
                    if let Some(name) = st.lookup_sender_display_name(uid) {
                        map.insert(uid.clone(), (name, None));
                    }
                }
            }
            (recent, map)
        })
        .await
        .unwrap_or_default();

        // Anti-ban cap: resolve at most 80 unknown UIDs via getprofiles/v2
        let unresolved: Vec<String> = remote_uids
            .iter()
            .filter(|uid| !known_map.contains_key(*uid))
            .take(80)
            .cloned()
            .collect();
        if !unresolved.is_empty() {
            if let Ok(profiles) = chat::get_user_profiles(&session, &unresolved).await {
                for prof in profiles {
                    if !prof.name.trim().is_empty() {
                        known_map.insert(prof.id, (prof.name, prof.avatar));
                    }
                }
            }
        }

        // Assemble final ordered list: recent active group speakers first, then remaining members A-Z
        let mut seen: HashSet<String> = HashSet::new();
        let mut out: Vec<GroupMember> = Vec::new();
        for (uid, name, avatar) in recent_senders {
            if uid != own_uid && seen.insert(uid.clone()) {
                let (best_name, best_avt) = known_map
                    .get(&uid)
                    .cloned()
                    .unwrap_or((name, avatar));
                out.push(GroupMember {
                    uid,
                    name: best_name,
                    avatar: best_avt,
                });
            }
        }
        let mut rest: Vec<GroupMember> = Vec::new();
        for uid in remote_uids {
            if uid == own_uid || !seen.insert(uid.clone()) {
                continue;
            }
            if let Some((name, avatar)) = known_map.remove(&uid) {
                if !name.trim().is_empty() {
                    rest.push(GroupMember { uid, name, avatar });
                }
            }
        }
        rest.sort_by_key(|a| a.name.to_lowercase());
        out.extend(rest);

        let _ = bg_tx.send(BgTaskResult::GroupMembersFetched {
            thread_id,
            members: out,
        });
    });
}
