//! Modern Zalo PC-inspired native `egui` UI for ZaloRust.
//!
//! Features:
//! - 3-column layout + collapsible Right Info Drawer (Thread Photos / Files / Links)
//! - Right-click context menus (Copy, Reply/Quote, Open Link, Save/Open File, Pin, Mute, Mark Read)
//! - Lightbox with Zoom (+/- & Ctrl+Scroll), Left/Right gallery navigation, Esc close, Copy to Clipboard
//! - Clickable HTTP/HTTPS links, Quick Emoji picker, Ctrl+V image paste, multi-file picker & drag-drop
//! - Keyboard shortcuts (Ctrl+K/Ctrl+F search, Esc), smart non-jumping scroll + "Tin mới nhất" button
//! - Optimistic sending status (⏳ -> ✓), Light/Dark theme & Small/Medium/Large font scale in config.toml

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use chrono::{Datelike, Local, TimeZone, Timelike};
use egui::epaint::Shadow;
use egui::{
    Align, Align2, Button, Color32, ColorImage, CornerRadius, CursorIcon, Frame, Id, Key, Layout,
    Margin, OpenUrl, Pos2, Rect, RichText, Sense, Stroke, TextEdit, TextureHandle, TextureOptions,
    UiBuilder, Vec2,
};
use zalo_proto::{LinkStatus, MentionSpec, PollInfo, QuoteRef, ZALO_REACTIONS};
use zalo_store::{
    decode_rgba, encode_png_from_rgba, fold_vietnamese, parse_reactions_json, CacheStats,
    MessageRecord, ReactionSummary, RecentEcardItem, RecentMediaItem, StarredMessageItem,
    StoreStats, ThreadRecord,
};

use zalo_sync::OAuthProvider;

use crate::config::{AppConfig, QuickReply, StorageBackend, WallpaperFit};
use crate::emoji::{self, TextSegment};
use crate::notify::DesktopNotifier;
use crate::phone_sync::PhoneSyncProgress;
use crate::theme::{self, AccentChoice, Palette, ThemePreset};
use crate::tray::TrayController;
use crate::updater::{self, UpdateInfo};
use crate::wallpaper;
use crate::worker::{
    spawn_worker, GroupMember, StickerPreview, UiCommand, WorkerEvent, WorkerHandle,
};

const MAX_UI_TEXTURES: usize = 64;
const MAX_AVATAR_TEXTURES: usize = 256;

const EMOJI_CAT_FACES: &[&str] = &[
    "😀", "😃", "😄", "😁", "😆", "😅", "🤣", "😂", "🙂", "😊", "😇", "🥰", "😍", "🤩", "😘", "😋",
    "😜", "🤪", "🤨", "🧐", "🤓", "😎", "🥳", "😏", "😒", "😞", "😔", "😟", "😕", "😢", "😭", "😤",
    "😠", "😡", "🤬", "😱", "😨", "😰", "🤔", "🤭", "🤫", "🤐", "😴", "🤤", "😷", "🤒", "🤕", "🤗",
];

const EMOJI_CAT_GESTURES: &[&str] = &[
    "👍", "👎", "👏", "🙌", "👐", "🤲", "🤝", "🙏", "✌️", "🤞", "🤟", "🤘", "👌", "🤏", "👈", "👉",
    "👆", "👇", "☝️", "✋", "🤚", "🖐️", "🖖", "👋", "🤙", "💪", "✍️", "👀", "👁️", "🧠", "🫡", "🫶",
];

const EMOJI_CAT_HEARTS: &[&str] = &[
    "❤️", "🧡", "💛", "💚", "💙", "💜", "🖤", "🤍", "🤎", "💔", "❣️", "💕", "💞", "💓", "💗", "💖",
    "💘", "💝", "💟", "🔥", "✨", "🌟", "💫", "💥", "💯", "💢", "💤", "🎉", "🎊", "🎈", "🎁", "🏆",
];

const EMOJI_CAT_OBJECTS: &[&str] = &[
    "☕", "🍵", "🍺", "🍻", "🥂", "🍷", "🎂", "🍰", "🍜", "🍕", "🍔", "🍟", "🌹", "🌸", "🌺", "🌻",
    "☀️", "🌙", "⭐", "🌈", "☔", "⚡", "❄️", "🇻🇳", "✅", "❌", "⚠️", "📌", "📎", "📷", "🎬", "🎵",
];

const STICKER_QUICK_KEYWORDS: &[&str] = &[
    "Củ hành",
    "Xin chào",
    "Haha",
    "Cảm ơn",
    "OK",
    "Yêu",
    "Buồn",
    "Chúc mừng",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PickerTab {
    Emoji,
    Sticker,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EmojiCategory {
    Faces,
    Gestures,
    Hearts,
    Objects,
}

impl EmojiCategory {
    fn emojis(self) -> &'static [&'static str] {
        match self {
            Self::Faces => EMOJI_CAT_FACES,
            Self::Gestures => EMOJI_CAT_GESTURES,
            Self::Hearts => EMOJI_CAT_HEARTS,
            Self::Objects => EMOJI_CAT_OBJECTS,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveTab {
    Dashboard,
    Chat,
    Contacts,
    VaultSettings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContactsSubTab {
    Friends,
    Groups,
    Birthdays,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    Appearance,
    CloudVault,
    PhoneSync,
    Updates,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ThreadFilter {
    All,
    Unread,
    Groups,
    Mentions,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InfoDrawerTab {
    Photos,
    Files,
    Links,
}

enum PendingAttachment {
    Image {
        bytes: Vec<u8>,
        filename: String,
        width: u32,
        height: u32,
        preview_tex: Option<TextureHandle>,
    },
    File {
        path: PathBuf,
        filename: String,
        size_bytes: i64,
    },
}

enum ChatDisplayGroup {
    Single(usize),
    Album(Vec<usize>),
}

#[derive(Debug, Clone)]
struct LightboxEntry {
    title: String,
    media_hash: Option<String>,
    fallback_url: Option<String>,
}

struct LightboxState {
    gallery: Vec<LightboxEntry>,
    index: usize,
    zoom: f32,
    texture: Option<TextureHandle>,
    raw_rgba: Option<(u32, u32, Vec<u8>)>,
}

impl LightboxState {
    fn current(&self) -> Option<&LightboxEntry> {
        self.gallery.get(self.index)
    }
}

#[derive(Debug, Clone)]
struct PendingOutbound {
    local_id: String,
    thread_id: String,
    content: String,
    failed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ComposerMention {
    uid: String,
    display: String,
}

#[derive(Default)]
struct BubbleActions {
    open_lightbox_key: Option<(Option<String>, Option<String>, String)>,
    save_file_req: Option<(Option<String>, Option<String>, String)>,
    open_file_req: Option<(Option<String>, Option<String>, String)>,
    reply_quote: Option<QuoteRef>,
    open_menu: Option<(MessageRecord, Pos2)>,
    send_reaction: Option<(MessageRecord, String)>,
    refresh_poll_id: Option<i64>,
    vote_poll_req: Option<(i64, Vec<i64>)>,
}

/// Bounded LRU texture cache so GPU/RAM memory stays flat while scrolling image-heavy chats.
struct LruTextureCache {
    map: HashMap<String, TextureHandle>,
    order: VecDeque<String>,
    requested: HashSet<String>,
    max_entries: usize,
}

impl LruTextureCache {
    fn new(max_entries: usize) -> Self {
        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
            requested: HashSet::new(),
            max_entries,
        }
    }

    fn get(&mut self, key: &str) -> Option<&TextureHandle> {
        if self.map.contains_key(key) {
            if let Some(pos) = self.order.iter().position(|k| k == key) {
                self.order.remove(pos);
            }
            self.order.push_back(key.to_string());
            return self.map.get(key);
        }
        None
    }

    fn peek(&self, key: &str) -> Option<&TextureHandle> {
        self.map.get(key)
    }

    fn mark_requested(&mut self, key: &str) -> bool {
        if self.map.contains_key(key) {
            return false;
        }
        self.requested.insert(key.to_string())
    }

    fn clear_requested(&mut self, key: &str) {
        self.requested.remove(key);
    }

    fn insert(&mut self, key: String, tex: TextureHandle) {
        self.requested.remove(&key);
        if let Some(pos) = self.order.iter().position(|k| k == &key) {
            self.order.remove(pos);
        }
        self.order.push_back(key.clone());
        self.map.insert(key, tex);
        while self.map.len() > self.max_entries {
            if let Some(oldest) = self.order.pop_front() {
                self.map.remove(&oldest);
            }
        }
    }
}

pub struct ZaloApp {
    worker: WorkerHandle,
    tray: Option<TrayController>,
    notifier: DesktopNotifier,

    tab: ActiveTab,
    settings_tab: SettingsTab,
    filter: ThreadFilter,
    config: AppConfig,
    applied_theme_key: Option<(ThemePreset, AccentChoice, i32)>,
    palette: Palette,

    logged_in: bool,
    display_name: String,
    uid: String,
    send2me_id: String,
    ws_status: LinkStatus,
    status_banner: String,
    error_banner: Option<String>,

    // QR Login state
    qr_matrix: Option<(usize, Vec<bool>)>,

    // Chat state
    threads: Vec<ThreadRecord>,
    selected_thread: Option<String>,
    loading_thread: bool,
    loading_thread_since: Option<Instant>,
    cloud_loading_threads: HashSet<String>,
    messages: Vec<MessageRecord>,
    thread_media: Vec<MessageRecord>,
    composer: String,
    search_query: String,
    search_results: Vec<MessageRecord>,

    // UX state: Drawer, Emoji/Sticker Popover, Context Menu, Reply, Edit, Polls, Smart Scroll
    show_info_drawer: bool,
    info_drawer_tab: InfoDrawerTab,
    show_emoji_picker: bool,
    emoji_picker_just_opened: bool,
    emoji_btn_anchor: Option<Pos2>,
    picker_tab: PickerTab,
    emoji_category: EmojiCategory,
    sticker_query: String,
    sticker_results: Vec<StickerPreview>,
    sticker_loading: bool,
    sticker_initial_loaded: bool,
    messages_limit: usize,
    pending_reply: Option<QuoteRef>,
    pending_edit: Option<MessageRecord>,
    msg_menu: Option<(MessageRecord, String, bool, Pos2)>,
    msg_menu_just_opened: bool,
    pinned_banners: HashMap<String, (String, String)>,
    pending_outbound: Vec<PendingOutbound>,
    acked_sent_ids: HashSet<String>,
    near_bottom: bool,
    force_scroll_bottom: bool,

    // Color Twemoji & Group Polls state
    emoji_textures: HashMap<String, TextureHandle>,
    emoji_requested: HashSet<String>,
    polls: HashMap<i64, PollInfo>,
    poll_requested: HashSet<i64>,
    show_create_poll: bool,
    poll_question: String,
    poll_options: Vec<String>,
    poll_allow_multi: bool,

    // Media & Avatar caches
    textures: LruTextureCache,
    avatars: LruTextureCache,
    pending_attachments: Vec<PendingAttachment>,
    attachment_seq: u64,
    prev_ctrl_v_down: bool,
    lightbox: Option<LightboxState>,
    forward_modal_msg: Option<MessageRecord>,
    forward_search: String,

    // Vault (DPAPI optional auto-unlock + RAM key during session)
    store_stats: StoreStats,
    cache_stats: CacheStats,
    vault_unlocked: bool,
    vault_passphrase_input: String,
    vault_remember_dpapi: bool,
    last_sync_summary: Option<String>,
    cloud_status: String,

    // Safe SHA-256 Auto-Update state
    available_update: Option<UpdateInfo>,
    update_banner_dismissed: bool,
    force_exit_for_update: bool,
    update_status: String,
    update_busy: bool,

    // Pure-Rust Phone Sync V2 (iOS / Mobile) state
    phone_sync_progress: PhoneSyncProgress,
    phone_sync_limit: usize,

    // 2-way real-time Typing Indicator & Peer Online Status state
    typing_peers: HashMap<String, (String, Instant)>,
    last_typing_sent: Option<(String, Instant)>,
    peer_online: HashMap<String, (bool, String, Instant)>,

    // Personal ZaloBT (Bảo Thuận) Dashboard stats
    dash_top_threads: Vec<(String, String, bool, i64, i64)>,
    dash_vault_uploaded_media: i64,
    dash_vault_pending_media: i64,
    dash_vault_uploaded_bytes: i64,
    dash_vault_pending_bytes: i64,
    dash_today_messages: i64,
    dash_daily_counts_7d: Vec<(String, i64)>,
    dash_recent_files: Vec<RecentMediaItem>,
    dash_today_birthdays: Vec<(String, String, Option<String>)>,
    dash_recent_ecards: Vec<RecentEcardItem>,

    // Phase 3 Lightweight UX: Quick Switcher (Ctrl+K) & In-Chat Search (Ctrl+F)
    show_quick_switcher: bool,
    quick_switcher_query: String,
    quick_switcher_idx: usize,
    quick_switcher_just_opened: bool,
    in_chat_search_open: bool,
    in_chat_search_query: String,
    in_chat_search_idx: usize,
    in_chat_search_just_opened: bool,
    scroll_to_msg_id: Option<String>,
    hovered_msg_id: Option<String>,

    // v0.3.0: Contacts directory, full avatar URL index, Auto-Drafts & Starred To-do
    contacts: Vec<ThreadRecord>,
    avatar_urls: HashMap<String, String>,
    contacts_subtab: ContactsSubTab,
    contacts_search: String,
    starred_messages: Vec<StarredMessageItem>,
    starred_ids: HashSet<String>,
    drafts: HashMap<String, String>,
    pending_jump_thread: Option<String>,
    pending_open_contact_search: Option<String>,

    // v0.3.3: @Mention Autocomplete, /Quick Replies & Quick Reply Settings editor
    group_members: HashMap<String, Vec<GroupMember>>,
    composer_mentions: Vec<ComposerMention>,
    composer_cursor_char: usize,
    composer_set_cursor: Option<usize>,
    popup_selected_idx: usize,
    dismissed_trigger_pos: Option<usize>,
    qr_edit_idx: Option<usize>,
    qr_shortcut_input: String,
    qr_title_input: String,
    qr_content_input: String,

    // Custom compressed soft-blur wallpaper (Dashboard & Chat)
    wallpaper_tex: Option<TextureHandle>,
    wallpaper_ambient_tex: Option<TextureHandle>,
    wallpaper_info: Option<(u32, u32, u64)>,
    wallpaper_loaded_key: Option<(String, i32)>,
    wallpaper_pending_reload: Option<(String, i32, Instant)>,
    wallpaper_busy: bool,
    wallpaper_status: Option<String>,
    show_wallpaper_popover: bool,
}

impl ZaloApp {
    pub fn new(cc: &eframe::CreationContext<'_>, data_dir: PathBuf) -> Self {
        theme::install_vietnamese_fonts(&cc.egui_ctx);
        let initial_preset = ThemePreset::ZaloBTSignature;
        let initial_accent = AccentChoice::Auto;
        let palette = theme::apply_theme(&cc.egui_ctx, initial_preset, initial_accent, 1.0);
        let tray = TrayController::try_init(cc, cc.egui_ctx.clone());
        let worker = spawn_worker(data_dir, cc.egui_ctx.clone());

        Self {
            worker,
            tray,
            notifier: DesktopNotifier::default(),
            tab: ActiveTab::Dashboard,
            settings_tab: SettingsTab::Appearance,
            filter: ThreadFilter::All,
            config: AppConfig::default(),
            applied_theme_key: Some((initial_preset, initial_accent, 100)),
            palette,
            logged_in: false,
            display_name: String::new(),
            uid: String::new(),
            send2me_id: String::new(),
            ws_status: LinkStatus::Connecting,
            status_banner: "Sẵn sàng. Bấm 'Tạo mã QR đăng nhập' để kết nối Zalo.".into(),
            error_banner: None,
            qr_matrix: None,
            threads: Vec::new(),
            selected_thread: None,
            loading_thread: false,
            loading_thread_since: None,
            cloud_loading_threads: HashSet::new(),
            messages: Vec::new(),
            thread_media: Vec::new(),
            composer: String::new(),
            search_query: String::new(),
            search_results: Vec::new(),
            show_info_drawer: false,
            info_drawer_tab: InfoDrawerTab::Photos,
            show_emoji_picker: false,
            emoji_picker_just_opened: false,
            emoji_btn_anchor: None,
            picker_tab: PickerTab::Emoji,
            emoji_category: EmojiCategory::Faces,
            sticker_query: String::new(),
            sticker_results: Vec::new(),
            sticker_loading: false,
            sticker_initial_loaded: false,
            messages_limit: 200,
            pending_reply: None,
            pending_edit: None,
            msg_menu: None,
            msg_menu_just_opened: false,
            pinned_banners: HashMap::new(),
            pending_outbound: Vec::new(),
            acked_sent_ids: HashSet::new(),
            near_bottom: true,
            force_scroll_bottom: true,
            emoji_textures: HashMap::new(),
            emoji_requested: HashSet::new(),
            polls: HashMap::new(),
            poll_requested: HashSet::new(),
            show_create_poll: false,
            poll_question: String::new(),
            poll_options: vec![String::new(), String::new()],
            poll_allow_multi: true,
            textures: LruTextureCache::new(MAX_UI_TEXTURES),
            avatars: LruTextureCache::new(MAX_AVATAR_TEXTURES),
            pending_attachments: Vec::new(),
            attachment_seq: 0,
            prev_ctrl_v_down: false,
            lightbox: None,
            forward_modal_msg: None,
            forward_search: String::new(),
            store_stats: StoreStats::default(),
            cache_stats: CacheStats::default(),
            vault_unlocked: false,
            vault_passphrase_input: String::new(),
            vault_remember_dpapi: true,
            last_sync_summary: None,
            cloud_status: String::new(),
            available_update: None,
            update_banner_dismissed: false,
            force_exit_for_update: false,
            update_status: format!("Phiên bản hiện tại: v{}", updater::CURRENT_VERSION),
            update_busy: false,
            phone_sync_progress: PhoneSyncProgress {
                running: false,
                progress: 0.0,
                discovered_convs: 0,
                imported_messages: 0,
                status: "Sẵn sàng đồng bộ tin nhắn từ iPhone / điện thoại qua giao thức Sync V2 thuần Rust.".into(),
            },
            phone_sync_limit: 150,
            typing_peers: HashMap::new(),
            last_typing_sent: None,
            peer_online: HashMap::new(),
            dash_top_threads: Vec::new(),
            dash_vault_uploaded_media: 0,
            dash_vault_pending_media: 0,
            dash_vault_uploaded_bytes: 0,
            dash_vault_pending_bytes: 0,
            dash_today_messages: 0,
            dash_daily_counts_7d: Vec::new(),
            dash_recent_files: Vec::new(),
            dash_today_birthdays: Vec::new(),
            dash_recent_ecards: Vec::new(),
            show_quick_switcher: false,
            quick_switcher_query: String::new(),
            quick_switcher_idx: 0,
            quick_switcher_just_opened: false,
            in_chat_search_open: false,
            in_chat_search_query: String::new(),
            in_chat_search_idx: 0,
            in_chat_search_just_opened: false,
            scroll_to_msg_id: None,
            hovered_msg_id: None,
            contacts: Vec::new(),
            avatar_urls: HashMap::new(),
            contacts_subtab: ContactsSubTab::Friends,
            contacts_search: String::new(),
            starred_messages: Vec::new(),
            starred_ids: HashSet::new(),
            drafts: HashMap::new(),
            pending_jump_thread: None,
            pending_open_contact_search: None,
            group_members: HashMap::new(),
            composer_mentions: Vec::new(),
            composer_cursor_char: 0,
            composer_set_cursor: None,
            popup_selected_idx: 0,
            dismissed_trigger_pos: None,
            qr_edit_idx: None,
            qr_shortcut_input: String::new(),
            qr_title_input: String::new(),
            qr_content_input: String::new(),
            wallpaper_tex: None,
            wallpaper_ambient_tex: None,
            wallpaper_info: None,
            wallpaper_loaded_key: None,
            wallpaper_pending_reload: None,
            wallpaper_busy: false,
            wallpaper_status: None,
            show_wallpaper_popover: false,
        }
    }

    fn open_dashboard(&mut self) {
        self.tab = ActiveTab::Dashboard;
        let _ = self.worker.cmd_tx.send(UiCommand::LoadDashboardStats);
    }

    fn open_contacts(&mut self) {
        self.tab = ActiveTab::Contacts;
        let _ = self.worker.cmd_tx.send(UiCommand::LoadContacts);
    }

    fn friendly_own_name(&self) -> &str {
        let trimmed = self.display_name.trim();
        if trimmed.is_empty() || trimmed.bytes().all(|b| b.is_ascii_digit()) {
            "Bảo Thuận"
        } else {
            trimmed
        }
    }

    fn current_theme_preset(&self) -> ThemePreset {
        ThemePreset::from_config(
            &self.config.desktop.theme_id,
            self.config.desktop.dark_mode,
        )
    }

    fn set_theme_preset(&mut self, ctx: &egui::Context, preset: ThemePreset) {
        self.config.desktop.theme_id = preset.id().to_string();
        self.config.desktop.dark_mode = preset.is_dark();
        self.ensure_theme(ctx);
    }

    fn ensure_theme(&mut self, ctx: &egui::Context) {
        let preset = self.current_theme_preset();
        let accent = AccentChoice::from_id(&self.config.desktop.accent_override);
        let key = (
            preset,
            accent,
            (self.config.desktop.font_scale * 100.0).round() as i32,
        );
        if self.applied_theme_key != Some(key) {
            self.palette =
                theme::apply_theme(ctx, preset, accent, self.config.desktop.font_scale);
            self.applied_theme_key = Some(key);
        }
    }

    fn drain_events(&mut self, ctx: &egui::Context) {
        while let Ok(ev) = self.worker.evt_rx.try_recv() {
            match ev {
                WorkerEvent::ConfigLoaded(cfg) => {
                    self.config = *cfg;
                    if !self.config.desktop.start_on_dashboard && self.tab == ActiveTab::Dashboard {
                        self.tab = ActiveTab::Chat;
                    }
                    self.ensure_theme(ctx);
                    if self.config.desktop.wallpaper_file.trim().is_empty() {
                        self.wallpaper_tex = None;
                        self.wallpaper_ambient_tex = None;
                        self.wallpaper_info = None;
                        self.wallpaper_loaded_key = None;
                        self.wallpaper_pending_reload = None;
                    } else {
                        self.schedule_wallpaper_blur_reload(true);
                    }
                }
                WorkerEvent::StatusBanner(s) => {
                    self.status_banner = s;
                    self.error_banner = None;
                }
                WorkerEvent::Error(e) => {
                    self.error_banner = Some(e);
                }
                WorkerEvent::QrReady {
                    width,
                    modules,
                    status_text,
                } => {
                    self.qr_matrix = Some((width, modules));
                    self.status_banner = status_text;
                    self.error_banner = None;
                }
                WorkerEvent::LoggedIn {
                    display_name,
                    uid,
                    send2me_id,
                } => {
                    self.logged_in = true;
                    self.display_name = display_name;
                    self.uid = uid;
                    self.send2me_id = send2me_id;
                    self.qr_matrix = None;
                    self.status_banner = "Đã đăng nhập Zalo (phiên được bảo vệ bằng DPAPI).".into();
                    if self.config.desktop.start_on_dashboard {
                        self.open_dashboard();
                    } else {
                        self.tab = ActiveTab::Chat;
                    }
                }
                WorkerEvent::LoggedOut => {
                    self.logged_in = false;
                    self.display_name.clear();
                    self.uid.clear();
                    self.send2me_id.clear();
                    self.qr_matrix = None;
                    self.selected_thread = None;
                    self.loading_thread = false;
                    self.loading_thread_since = None;
                    self.cloud_loading_threads.clear();
                    self.messages.clear();
                    self.thread_media.clear();
                    self.pending_outbound.clear();
                    self.status_banner = "Đã đăng xuất và xóa phiên an toàn.".into();
                }
                WorkerEvent::WsStatus(st) => {
                    let newly_rejected = matches!(st, LinkStatus::AuthRejected { .. })
                        && !matches!(self.ws_status, LinkStatus::AuthRejected { .. });
                    self.ws_status = st.clone();
                    if let LinkStatus::AuthRejected { code } = st {
                        let msg = session_expired_reason_vi(code);
                        self.error_banner = Some(msg.clone());
                        if newly_rejected {
                            let window_hidden = self
                                .tray
                                .as_ref()
                                .map(|t| !t.is_window_visible())
                                .unwrap_or(false);
                            let focused = ctx.input(|i| i.focused);
                            if window_hidden || !focused {
                                self.notifier.notify_incoming_message(
                                    "ZaloBT — Phiên đăng nhập bị ngắt",
                                    &msg,
                                    self.config.desktop.enable_toast,
                                    false,
                                );
                            }
                        }
                    } else if matches!(st, LinkStatus::Online) {
                        self.error_banner = None;
                    }
                }
                WorkerEvent::ThreadsLoaded(list) => {
                    for t in &list {
                        if let Some(ref url) = t.avatar {
                            if !url.is_empty() {
                                self.avatar_urls.insert(t.id.clone(), url.clone());
                            }
                        }
                    }
                    self.threads = list;
                }
                WorkerEvent::MessagesLoaded {
                    thread_id,
                    messages,
                } => {
                    self.typing_peers.remove(&thread_id);
                    if self.selected_thread.as_deref() == Some(thread_id.as_str()) {
                        let known_ids: HashSet<&str> =
                            messages.iter().map(|m| m.msg_id.as_str()).collect();
                        self.pending_outbound
                            .retain(|p| p.thread_id != thread_id || !known_ids.contains(p.local_id.as_str()));
                        self.messages = messages;
                        self.loading_thread = false;
                        self.loading_thread_since = None;
                    }
                }
                WorkerEvent::ThreadCloudLoading { thread_id, loading } => {
                    if loading {
                        self.cloud_loading_threads.insert(thread_id);
                    } else {
                        self.cloud_loading_threads.remove(&thread_id);
                    }
                }
                WorkerEvent::ThreadMediaLoaded { thread_id, items } => {
                    if self.selected_thread.as_deref() == Some(thread_id.as_str()) {
                        self.thread_media = items;
                    }
                }
                WorkerEvent::GroupMembersLoaded { thread_id, members } => {
                    for m in &members {
                        if let Some(ref url) = m.avatar {
                            if !url.is_empty() {
                                self.avatar_urls.insert(m.uid.clone(), url.clone());
                            }
                        }
                    }
                    self.group_members.insert(thread_id, members);
                }
                WorkerEvent::MessageSendAck { local_id, success } => {
                    if success {
                        self.acked_sent_ids.insert(local_id.clone());
                        self.pending_outbound.retain(|p| p.local_id != local_id);
                    } else if let Some(item) =
                        self.pending_outbound.iter_mut().find(|p| p.local_id == local_id)
                    {
                        item.failed = true;
                    }
                }
                WorkerEvent::SearchResults(hits) => {
                    self.search_results = hits;
                }
                WorkerEvent::StatsUpdated { store, cache } => {
                    if let Some(ref tray) = self.tray {
                        tray.update_unread(store.total_unread);
                    }
                    self.store_stats = store;
                    self.cache_stats = cache;
                }
                WorkerEvent::VaultStateChanged { unlocked } => {
                    self.vault_unlocked = unlocked;
                }
                WorkerEvent::ThumbnailDecoded {
                    thumb_hash,
                    width,
                    height,
                    rgba,
                } => {
                    let color_img =
                        ColorImage::from_rgba_unmultiplied([width as usize, height as usize], &rgba);
                    let tex = ctx.load_texture(
                        format!("thumb_{thumb_hash}"),
                        color_img,
                        TextureOptions::LINEAR,
                    );
                    self.textures.insert(thumb_hash, tex);
                }
                WorkerEvent::AvatarDecoded {
                    id,
                    width,
                    height,
                    mut rgba,
                } => {
                    mask_circle_rgba(width, height, &mut rgba);
                    let color_img =
                        ColorImage::from_rgba_unmultiplied([width as usize, height as usize], &rgba);
                    let tex = ctx.load_texture(
                        format!("ava_{id}"),
                        color_img,
                        TextureOptions::LINEAR,
                    );
                    self.avatars.insert(id, tex);
                }
                WorkerEvent::AvatarFailed(id) => {
                    self.avatars.clear_requested(&id);
                }
                WorkerEvent::ContactsLoaded(list) => {
                    for t in &list {
                        if let Some(ref url) = t.avatar {
                            if !url.is_empty() {
                                self.avatar_urls.insert(t.id.clone(), url.clone());
                            }
                        }
                    }
                    self.contacts = list;
                }
                WorkerEvent::StarredMessagesLoaded(list) => {
                    self.starred_ids = list.iter().map(|m| m.msg_id.clone()).collect();
                    self.starred_messages = list;
                }
                WorkerEvent::FullImageDecoded {
                    width,
                    height,
                    rgba,
                } => {
                    if let Some(ref mut lb) = self.lightbox {
                        let color_img = ColorImage::from_rgba_unmultiplied(
                            [width as usize, height as usize],
                            &rgba,
                        );
                        lb.texture = Some(ctx.load_texture(
                            format!("lightbox_full_{}", lb.index),
                            color_img,
                            TextureOptions::LINEAR,
                        ));
                        lb.raw_rgba = Some((width, height, rgba));
                    }
                }
                WorkerEvent::EmojiPngDecoded {
                    codepoint,
                    width,
                    height,
                    rgba,
                } => {
                    let color_img = ColorImage::from_rgba_unmultiplied(
                        [width as usize, height as usize],
                        &rgba,
                    );
                    let tex = ctx.load_texture(
                        format!("twemoji_{codepoint}"),
                        color_img,
                        TextureOptions::LINEAR,
                    );
                    self.emoji_textures.insert(codepoint, tex);
                }
                WorkerEvent::StickersFound(items) => {
                    self.sticker_loading = false;
                    self.sticker_results = items;
                }
                WorkerEvent::PollLoaded(info) => {
                    if info.poll_id > 0 {
                        self.polls.insert(info.poll_id, info);
                    }
                }
                WorkerEvent::PinnedBanner {
                    thread_id,
                    sender,
                    preview,
                } => {
                    self.pinned_banners.insert(thread_id, (sender, preview));
                }
                WorkerEvent::IncomingNotification {
                    title,
                    body,
                    thread_id,
                    total_unread,
                } => {
                    self.typing_peers.remove(&thread_id);
                    if let Some(ref tray) = self.tray {
                        tray.update_unread(total_unread);
                    }
                    let window_hidden = self
                        .tray
                        .as_ref()
                        .map(|t| !t.is_window_visible())
                        .unwrap_or(false);
                    let focused = ctx.input(|i| i.focused);
                    let active_same = self.selected_thread.as_deref() == Some(thread_id.as_str());
                    if window_hidden || !focused || !active_same {
                        self.notifier.notify_incoming_message(
                            &title,
                            &body,
                            self.config.desktop.enable_toast,
                            self.config.desktop.toast_hide_preview,
                        );
                    }
                }
                WorkerEvent::AutoSyncCompleted {
                    pushed,
                    pulled,
                    media_archived,
                    ts_ms,
                } => {
                    let time_str = Local
                        .timestamp_millis_opt(ts_ms)
                        .single()
                        .map(|dt| dt.format("%H:%M:%S").to_string())
                        .unwrap_or_default();
                    self.last_sync_summary = Some(format!(
                        "Lần đồng bộ cuối lúc {time_str} (đẩy {pushed} tin, kéo {pulled} tin, archive {media_archived} media)."
                    ));
                }
                WorkerEvent::UpdateCheckResult(res) => {
                    self.update_busy = false;
                    match res {
                        Ok(Some(info)) => {
                            self.update_status = format!(
                                "Có phiên bản mới v{} (hiện tại v{}) — đã sẵn sàng xác thực SHA-256.",
                                info.version,
                                updater::CURRENT_VERSION
                            );
                            self.update_banner_dismissed = false;
                            self.available_update = Some(info);
                        }
                        Ok(None) => {
                            self.available_update = None;
                            self.update_status = format!(
                                "Bạn đang dùng phiên bản mới nhất (v{}).",
                                updater::CURRENT_VERSION
                            );
                        }
                        Err(e) => {
                            self.update_status = format!("Kiểm tra cập nhật thất bại: {e}");
                        }
                    }
                }
                WorkerEvent::UpdateReadyToRestart(msg) => {
                    self.update_busy = false;
                    self.force_exit_for_update = true;
                    self.update_status = msg.clone();
                    self.status_banner = msg;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                WorkerEvent::CloudStorageStatus(msg) => {
                    self.cloud_status = msg;
                }
                WorkerEvent::PhoneSyncUpdated(prog) => {
                    self.phone_sync_progress = prog;
                }
                WorkerEvent::TypingUpdated {
                    thread_id,
                    sender_name,
                    is_typing,
                } => {
                    if is_typing {
                        self.typing_peers.insert(
                            thread_id,
                            (sender_name, Instant::now() + Duration::from_secs(6)),
                        );
                    } else {
                        self.typing_peers.remove(&thread_id);
                    }
                }
                WorkerEvent::OwnProfileUpdated {
                    display_name,
                    avatar_url,
                } => {
                    if !display_name.trim().is_empty() {
                        self.display_name = display_name;
                    }
                    if let Some(ref url) = avatar_url {
                        let own_id = self.uid.clone();
                        self.request_avatar_if_needed(&own_id, Some(url.as_str()));
                    }
                }
                WorkerEvent::PeerOnlineStatus {
                    thread_id,
                    is_online,
                    label,
                } => {
                    self.peer_online
                        .insert(thread_id, (is_online, label, Instant::now()));
                }
                WorkerEvent::DashboardStatsLoaded {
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
                } => {
                    self.dash_top_threads = top_threads;
                    self.dash_vault_uploaded_media = vault_uploaded_media;
                    self.dash_vault_pending_media = vault_pending_media;
                    self.dash_vault_uploaded_bytes = vault_uploaded_bytes;
                    self.dash_vault_pending_bytes = vault_pending_bytes;
                    self.dash_today_messages = today_messages;
                    self.dash_daily_counts_7d = daily_counts_7d;
                    self.dash_recent_files = recent_files;
                    self.dash_today_birthdays = today_birthdays;
                    self.dash_recent_ecards = recent_ecards;
                }
                WorkerEvent::WallpaperLoaded {
                    filename,
                    blur_tenths,
                    width,
                    height,
                    rgba,
                    ambient_width,
                    ambient_height,
                    ambient_rgba,
                    disk_bytes,
                    saved_width,
                    saved_height,
                    status_note,
                } => {
                    let img =
                        ColorImage::from_rgba_unmultiplied([width as usize, height as usize], &rgba);
                    let tex = ctx.load_texture(
                        format!("custom_wallpaper_{filename}_{blur_tenths}"),
                        img,
                        TextureOptions::LINEAR,
                    );
                    let amb_img = ColorImage::from_rgba_unmultiplied(
                        [ambient_width as usize, ambient_height as usize],
                        &ambient_rgba,
                    );
                    let amb_tex = ctx.load_texture(
                        format!("custom_wallpaper_amb_{filename}"),
                        amb_img,
                        TextureOptions::LINEAR,
                    );
                    self.wallpaper_tex = Some(tex);
                    self.wallpaper_ambient_tex = Some(amb_tex);
                    self.wallpaper_info = Some((saved_width, saved_height, disk_bytes));
                    self.wallpaper_loaded_key = Some((filename.clone(), blur_tenths));
                    self.wallpaper_busy = false;
                    let is_new_import = status_note.is_some();
                    if let Some(note) = status_note {
                        self.wallpaper_status = Some(note.clone());
                        self.status_banner = note;
                        self.error_banner = None;
                    }
                    if is_new_import || self.config.desktop.wallpaper_file != filename {
                        self.config.desktop.wallpaper_file = filename;
                        if !self.config.desktop.wallpaper_on_dashboard
                            && !self.config.desktop.wallpaper_on_chat
                        {
                            self.config.desktop.wallpaper_on_dashboard = true;
                            self.config.desktop.wallpaper_on_chat = true;
                        }
                        let _ = self
                            .worker
                            .cmd_tx
                            .send(UiCommand::SaveConfig(Box::new(self.config.clone())));
                    }
                }
                WorkerEvent::WallpaperLoadFailed(err) => {
                    self.wallpaper_busy = false;
                    self.wallpaper_status = Some(format!("⚠ {err}"));
                    self.error_banner = Some(err);
                }
                WorkerEvent::WallpaperCleared => {
                    self.wallpaper_busy = false;
                    self.wallpaper_tex = None;
                    self.wallpaper_ambient_tex = None;
                    self.wallpaper_info = None;
                    self.wallpaper_loaded_key = None;
                    self.wallpaper_pending_reload = None;
                    self.wallpaper_status = Some("Đã gỡ ảnh nền tùy chỉnh.".into());
                }
            }
        }
    }

    fn handle_global_shortcuts(&mut self, ctx: &egui::Context) {
        if !self.logged_in {
            return;
        }

        // Ctrl+K -> Open / Toggle Quick Switcher modal from ANY tab (Dashboard, Chat, Settings)
        if ctx.input(|i| i.modifiers.command && i.key_pressed(Key::K)) {
            self.show_quick_switcher = !self.show_quick_switcher;
            if self.show_quick_switcher {
                self.quick_switcher_query.clear();
                self.quick_switcher_idx = 0;
                self.quick_switcher_just_opened = true;
            }
            return;
        }

        // Alt+1 / Alt+2 / Alt+3 / Alt+4 -> Fast tab switching across the whole app
        if ctx.input(|i| i.modifiers.alt && !i.modifiers.command && i.key_pressed(Key::Num1)) {
            self.open_dashboard();
        } else if ctx.input(|i| i.modifiers.alt && !i.modifiers.command && i.key_pressed(Key::Num2))
        {
            self.tab = ActiveTab::Chat;
        } else if ctx.input(|i| i.modifiers.alt && !i.modifiers.command && i.key_pressed(Key::Num3))
        {
            self.open_contacts();
        } else if ctx.input(|i| i.modifiers.alt && !i.modifiers.command && i.key_pressed(Key::Num4))
        {
            self.tab = ActiveTab::VaultSettings;
        }

        // Ctrl+B -> Collapse / expand conversation sidebar (in Chat tab)
        if self.tab == ActiveTab::Chat && ctx.input(|i| i.modifiers.command && i.key_pressed(Key::B))
        {
            self.config.desktop.sidebar_collapsed = !self.config.desktop.sidebar_collapsed;
            let _ = self
                .worker
                .cmd_tx
                .send(UiCommand::SaveConfig(Box::new(self.config.clone())));
        }

        // Ctrl+F -> In-chat search bar when a thread is open, otherwise sidebar search
        if self.tab == ActiveTab::Chat && ctx.input(|i| i.modifiers.command && i.key_pressed(Key::F))
        {
            if self.selected_thread.is_some() {
                self.in_chat_search_open = true;
                self.in_chat_search_just_opened = true;
            } else {
                self.config.desktop.sidebar_collapsed = false;
                ctx.memory_mut(|m| m.request_focus(Id::new("sidebar_search_input")));
            }
        }

        // Escape cascade: Quick Switcher -> In-Chat Search -> Lightbox -> Context Menu -> Create Poll -> Forward -> Composer Popup (@ / /) -> Edit -> Reply -> Attachments -> Emoji Popover -> Sidebar Search
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            let active_popup_pos = if self.tab == ActiveTab::Chat {
                let is_grp = self
                    .selected_thread
                    .as_deref()
                    .and_then(|t| self.threads.iter().find(|x| x.id == t))
                    .map(|t| t.is_group)
                    .unwrap_or(false);
                let cursor = self
                    .composer_cursor_char
                    .min(self.composer.chars().count());
                detect_slash_trigger(&self.composer, cursor)
                    .map(|(pos, _)| pos)
                    .or_else(|| {
                        if is_grp {
                            detect_mention_trigger(&self.composer, cursor, &self.composer_mentions)
                                .map(|(pos, _)| pos)
                        } else {
                            None
                        }
                    })
                    .filter(|pos| self.dismissed_trigger_pos != Some(*pos))
            } else {
                None
            };
            if self.show_quick_switcher {
                self.show_quick_switcher = false;
            } else if self.in_chat_search_open {
                self.in_chat_search_open = false;
                self.in_chat_search_query.clear();
                self.scroll_to_msg_id = None;
            } else if self.lightbox.is_some() {
                self.lightbox = None;
            } else if self.msg_menu.is_some() {
                self.msg_menu = None;
            } else if self.show_create_poll {
                self.show_create_poll = false;
            } else if self.forward_modal_msg.is_some() {
                self.forward_modal_msg = None;
                self.forward_search.clear();
            } else if let Some(pos) = active_popup_pos {
                self.dismissed_trigger_pos = Some(pos);
            } else if self.pending_edit.is_some() {
                self.pending_edit = None;
                self.composer.clear();
                self.composer_mentions.clear();
                self.dismissed_trigger_pos = None;
            } else if self.pending_reply.is_some() {
                self.pending_reply = None;
            } else if !self.pending_attachments.is_empty() {
                self.pending_attachments.clear();
            } else if self.show_emoji_picker {
                self.show_emoji_picker = false;
            } else if !self.search_query.is_empty() {
                self.search_query.clear();
                self.search_results.clear();
            }
        }
    }

    fn handle_close_to_tray(&self, ctx: &egui::Context) {
        if ctx.input(|i| i.viewport().close_requested()) {
            let force_quit = self.force_exit_for_update
                || self
                    .tray
                    .as_ref()
                    .map(|t| t.is_quit_requested())
                    .unwrap_or(true);
            if self.config.desktop.close_to_tray && !force_quit {
                if let Some(ref tray) = self.tray {
                    ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                    tray.hide_window();
                }
            }
        }
    }

    fn handle_clipboard_and_drop(&mut self, ctx: &egui::Context, _thread_id: &str, _is_group: bool) {
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        if !dropped.is_empty() {
            for path in dropped {
                self.stage_path_attachment(ctx, path);
            }
            ctx.memory_mut(|m| m.request_focus(Id::new("chat_composer_input")));
        }

        // egui-winit 0.31 intercepts Ctrl+V and returns early without emitting Event::Key(V, pressed=true)
        // when the clipboard contains an image (because clipboard.get() only reads text).
        // Detect Ctrl+V via Win32 rising-edge key state (focused window) + cross-platform egui fallback.
        let focused = ctx.input(|i| i.focused);
        let win_ctrl_v = poll_win32_ctrl_v_edge(focused, &mut self.prev_ctrl_v_down);
        let egui_ctrl_v = !win_ctrl_v
            && ctx.input(|i| {
                i.events.iter().any(|ev| {
                    matches!(
                        ev,
                        egui::Event::Key {
                            key: Key::V,
                            pressed: true,
                            modifiers,
                            ..
                        } if modifiers.command
                    )
                })
            });
        if (win_ctrl_v || egui_ctrl_v) && self.try_paste_clipboard_media(ctx, false) {
            ctx.memory_mut(|m| m.request_focus(Id::new("chat_composer_input")));
        }
    }

    fn try_paste_clipboard_media(&mut self, ctx: &egui::Context, report_empty: bool) -> bool {
        // 1. Raw image bitmap in clipboard (Win+Shift+S, Snipping Tool, PrtSc, Copy Image)
        if let Ok(mut cb) = arboard::Clipboard::new() {
            if let Ok(img) = cb.get_image() {
                let w = img.width as u32;
                let h = img.height as u32;
                let rgba = img.bytes.into_owned();
                if let Ok(png_bytes) = encode_png_from_rgba(w, h, &rgba) {
                    self.attachment_seq = self.attachment_seq.wrapping_add(1);
                    let color_img =
                        ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
                    let tex = ctx.load_texture(
                        format!("staged_clip_{}", self.attachment_seq),
                        color_img,
                        TextureOptions::LINEAR,
                    );
                    self.pending_attachments.push(PendingAttachment::Image {
                        bytes: png_bytes,
                        filename: format!(
                            "clipboard_{}_{}.png",
                            chrono::Utc::now().timestamp_millis(),
                            self.attachment_seq
                        ),
                        width: w,
                        height: h,
                        preview_tex: Some(tex),
                    });
                    let total = self.pending_attachments.len();
                    self.status_banner = format!(
                        "Đã dán ảnh vào khung soạn ({w}×{h} • tổng {total} đính kèm). Nhấn Enter hoặc bấm Gửi để gửi."
                    );
                    return true;
                }
            }
        }

        // 2. Copied files/images from Windows Explorer (CF_HDROP) -> ALWAYS stage, never auto-send!
        let files = read_clipboard_file_paths();
        if !files.is_empty() {
            let added = files.len();
            for path in files {
                self.stage_path_attachment(ctx, path);
            }
            let total = self.pending_attachments.len();
            self.status_banner = format!(
                "Đã đính kèm {added} ảnh/tệp từ Clipboard (tổng {total} đính kèm). Nhấn Enter hoặc bấm Gửi để gửi."
            );
            return true;
        }

        if report_empty {
            self.status_banner =
                "Clipboard hiện không có hình ảnh hoặc tệp nào để dán.".into();
        }
        false
    }

    fn stage_path_attachment(&mut self, ctx: &egui::Context, path: PathBuf) {
        let filename = path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "attachment.bin".into());
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        if matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp" | "gif") {
            if let Ok(bytes) = std::fs::read(&path) {
                if let Ok((w, h, rgba)) = decode_rgba(&bytes) {
                    self.attachment_seq = self.attachment_seq.wrapping_add(1);
                    let color_img =
                        ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba);
                    let tex = ctx.load_texture(
                        format!("staged_img_{}", self.attachment_seq),
                        color_img,
                        TextureOptions::LINEAR,
                    );
                    self.pending_attachments.push(PendingAttachment::Image {
                        bytes,
                        filename,
                        width: w,
                        height: h,
                        preview_tex: Some(tex),
                    });
                    return;
                }
            }
        }
        let size_bytes = std::fs::metadata(&path)
            .map(|m| m.len() as i64)
            .unwrap_or(0);
        self.pending_attachments.push(PendingAttachment::File {
            path,
            filename,
            size_bytes,
        });
    }

    fn open_lightbox_for(&mut self, media_hash: Option<String>, fallback_url: Option<String>, title: String) {
        let mut gallery: Vec<LightboxEntry> = self
            .messages
            .iter()
            .filter(|m| is_photo_msg(m))
            .map(|m| LightboxEntry {
                title: m
                    .media_filename
                    .clone()
                    .unwrap_or_else(|| "image.jpg".into()),
                media_hash: m.media_hash.clone(),
                fallback_url: m.media_url.clone().or_else(|| m.media_thumb_url.clone()),
            })
            .collect();

        // Also include photos from thread_media gallery not yet in visible messages window
        for m in &self.thread_media {
            if is_photo_msg(m)
                && !gallery
                    .iter()
                    .any(|g| g.media_hash.is_some() && g.media_hash == m.media_hash)
            {
                gallery.push(LightboxEntry {
                    title: m
                        .media_filename
                        .clone()
                        .unwrap_or_else(|| "image.jpg".into()),
                    media_hash: m.media_hash.clone(),
                    fallback_url: m.media_url.clone().or_else(|| m.media_thumb_url.clone()),
                });
            }
        }

        let target_idx = gallery
            .iter()
            .position(|g| {
                (media_hash.is_some() && g.media_hash == media_hash)
                    || (fallback_url.is_some() && g.fallback_url == fallback_url)
            })
            .unwrap_or_else(|| {
                gallery.push(LightboxEntry {
                    title,
                    media_hash: media_hash.clone(),
                    fallback_url: fallback_url.clone(),
                });
                gallery.len() - 1
            });

        self.lightbox = Some(LightboxState {
            gallery,
            index: target_idx,
            zoom: 1.0,
            texture: None,
            raw_rgba: None,
        });
        let _ = self.worker.cmd_tx.send(UiCommand::RequestFullImage {
            media_hash,
            fallback_url,
        });
    }

    fn navigate_lightbox(&mut self, delta: isize) {
        let Some(ref mut lb) = self.lightbox else {
            return;
        };
        if lb.gallery.len() <= 1 {
            return;
        }
        let len = lb.gallery.len() as isize;
        let next = (lb.index as isize + delta).rem_euclid(len) as usize;
        lb.index = next;
        lb.zoom = 1.0;
        lb.texture = None;
        lb.raw_rgba = None;
        if let Some(entry) = lb.gallery.get(next).cloned() {
            let _ = self.worker.cmd_tx.send(UiCommand::RequestFullImage {
                media_hash: entry.media_hash,
                fallback_url: entry.fallback_url,
            });
        }
    }

    fn request_avatar_if_needed(&mut self, id: &str, avatar_url: Option<&str>) {
        if let Some(url) = avatar_url {
            if !url.is_empty() && self.avatars.mark_requested(id) {
                let _ = self.worker.cmd_tx.send(UiCommand::RequestAvatar {
                    id: id.to_string(),
                    url: url.to_string(),
                });
            }
        }
    }

    fn select_thread(&mut self, tid: String) {
        let changed = self.selected_thread.as_deref() != Some(tid.as_str());
        if changed {
            // Save outgoing thread draft & restore incoming thread draft (0 disk I/O)
            if let Some(prev_tid) = self.selected_thread.clone() {
                if self.pending_edit.is_none() {
                    if self.composer.trim().is_empty() {
                        self.drafts.remove(&prev_tid);
                    } else {
                        self.drafts.insert(prev_tid, self.composer.clone());
                    }
                }
            }
            self.composer = self.drafts.get(&tid).cloned().unwrap_or_default();
            self.composer_mentions.clear();
            self.composer_cursor_char = self.composer.chars().count();
            self.composer_set_cursor = None;
            self.popup_selected_idx = 0;
            self.dismissed_trigger_pos = None;
        }
        self.selected_thread = Some(tid.clone());
        if changed {
            // Immediately clear previous thread's messages so Thread A's content
            // can never remain visible under Thread B's header while loading.
            self.messages.clear();
            self.thread_media.clear();
            self.loading_thread = true;
            self.loading_thread_since = Some(Instant::now());
            self.in_chat_search_open = false;
            self.in_chat_search_query.clear();
            self.in_chat_search_idx = 0;
            self.scroll_to_msg_id = None;
        }
        self.messages_limit = 200;
        self.pending_reply = None;
        self.pending_edit = None;
        self.msg_menu = None;
        self.show_emoji_picker = false;
        self.show_create_poll = false;
        self.force_scroll_bottom = true;
        self.near_bottom = true;
        let _ = self.worker.cmd_tx.send(UiCommand::SelectThread(tid));
    }

    fn find_my_documents_id(&self) -> Option<String> {
        if !self.send2me_id.trim().is_empty() {
            return Some(self.send2me_id.clone());
        }
        self.threads
            .iter()
            .find(|t| {
                let f = fold_vietnamese(&t.name);
                f.contains("my document") || f.contains("cloud cua toi")
            })
            .map(|t| t.id.clone())
    }

    fn open_my_documents(&mut self) {
        if let Some(id) = self.find_my_documents_id() {
            self.tab = ActiveTab::Chat;
            self.select_thread(id);
        } else {
            self.status_banner =
                "Đang đồng bộ danh bạ để nạp My Documents (Cloud của tôi)...".into();
            let _ = self.worker.cmd_tx.send(UiCommand::RefreshDirectory);
        }
    }

    fn ensure_emoji_requested(&mut self, codepoint: &str) {
        if !self.emoji_textures.contains_key(codepoint)
            && self.emoji_requested.insert(codepoint.to_string())
        {
            let _ = self
                .worker
                .cmd_tx
                .send(UiCommand::RequestEmojiPng(codepoint.to_string()));
        }
    }

    fn trigger_sticker_search(&mut self, keyword: &str) {
        let kw = keyword.trim();
        if kw.is_empty() {
            return;
        }
        self.sticker_query = kw.to_string();
        self.sticker_loading = true;
        self.sticker_initial_loaded = true;
        let _ = self
            .worker
            .cmd_tx
            .send(UiCommand::SearchStickers(kw.to_string()));
    }

    /// Left Zalo-style 58px Navigation Rail.
    fn render_nav_rail(&mut self, ctx: &egui::Context) {
        let p = self.palette;
        let rail_frame = Frame::new()
            .fill(p.nav_bg)
            .inner_margin(Margin::symmetric(8, 12));

        egui::SidePanel::left("nav_rail")
            .exact_width(58.0)
            .resizable(false)
            .frame(rail_frame)
            .show(ctx, |ui| {
                ui.vertical_centered(|ui| {
                    // Single merged Avatar button at top of Nav Rail -> opens personal Dashboard
                    let (ava_rect, ava_resp) =
                        ui.allocate_exact_size(Vec2::splat(42.0), Sense::click());
                    let own_name = self.friendly_own_name().to_string();
                    let ava_fallback = if self.display_name.trim().is_empty()
                        || self.display_name.trim().bytes().all(|b| b.is_ascii_digit())
                    {
                        "Bảo Thuận"
                    } else {
                        self.display_name.trim()
                    };
                    if self.tab == ActiveTab::Dashboard {
                        ui.painter().circle_stroke(
                            ava_rect.center(),
                            20.5,
                            Stroke::new(2.4_f32, p.accent),
                        );
                    } else if ava_resp.hovered() {
                        ui.painter().circle_stroke(
                            ava_rect.center(),
                            20.5,
                            Stroke::new(1.6_f32, p.accent.gamma_multiply(0.65)),
                        );
                    }
                    theme::draw_avatar(
                        ui,
                        ava_rect.center(),
                        18.5,
                        &self.uid,
                        ava_fallback,
                        false,
                        self.avatars.peek(&self.uid),
                        p.nav_bg,
                    );
                    if self.logged_in {
                        let dot_color = match &self.ws_status {
                            LinkStatus::Online => p.online_green,
                            LinkStatus::Connecting | LinkStatus::Reconnecting { .. } => {
                                p.warn_amber
                            }
                            LinkStatus::AuthRejected { .. } => p.badge_red,
                        };
                        let dot_pos = Pos2::new(ava_rect.max.x - 5.0, ava_rect.max.y - 5.0);
                        ui.painter().circle_filled(dot_pos, 6.0, p.nav_bg);
                        ui.painter().circle_filled(dot_pos, 4.4, dot_color);
                    }
                    let status_tip = if self.logged_in {
                        let state_vi = match self.ws_status {
                            LinkStatus::Online => "Trực tuyến",
                            LinkStatus::Connecting => "Đang kết nối...",
                            LinkStatus::Reconnecting { .. } => "Đang kết nối lại...",
                            LinkStatus::AuthRejected { .. } => "Phiên hết hạn",
                        };
                        format!(
                            "ZaloBT — Bảo Thuận (v{}) • {own_name} ({state_vi})\nBấm để mở Dashboard (Alt+1)",
                            updater::CURRENT_VERSION
                        )
                    } else {
                        format!(
                            "ZaloBT — Bảo Thuận (v{}) • Bấm để xem Dashboard",
                            updater::CURRENT_VERSION
                        )
                    };
                    if ava_resp
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text(status_tip)
                        .clicked()
                    {
                        self.open_dashboard();
                    }

                    ui.add_space(14.0);

                    if theme::nav_rail_button(
                        ui,
                        "💬",
                        "Trò chuyện (Alt+2 • Ctrl+K tìm nhanh)",
                        self.tab == ActiveTab::Chat,
                        self.store_stats.total_unread,
                        &p,
                    )
                    .clicked()
                    {
                        self.tab = ActiveTab::Chat;
                    }

                    ui.add_space(6.0);

                    if theme::nav_rail_button(
                        ui,
                        "👥",
                        "Danh bạ Zalo & Nhóm (Alt+3)",
                        self.tab == ActiveTab::Contacts,
                        0,
                        &p,
                    )
                    .clicked()
                    {
                        self.open_contacts();
                    }

                    ui.add_space(6.0);

                    if theme::nav_rail_button(
                        ui,
                        "⚙",
                        "Kho E2EE & Cài đặt (Alt+4)",
                        self.tab == ActiveTab::VaultSettings,
                        0,
                        &p,
                    )
                    .clicked()
                    {
                        self.tab = ActiveTab::VaultSettings;
                    }

                    ui.with_layout(Layout::bottom_up(Align::Center), |ui| {
                        if self.logged_in
                            && theme::nav_rail_button(ui, "⏻", "Đăng xuất", false, 0, &p).clicked()
                        {
                            let _ = self.worker.cmd_tx.send(UiCommand::Logout);
                        }

                        if self.tray.is_some() {
                            ui.add_space(4.0);
                            if theme::nav_rail_button(
                                ui,
                                "⬇",
                                "Thu gọn xuống khay hệ thống (System Tray)",
                                false,
                                0,
                                &p,
                            )
                            .clicked()
                            {
                                if let Some(ref tray) = self.tray {
                                    tray.hide_window();
                                }
                            }
                        }

                        ui.add_space(4.0);
                        let cur_preset = self.current_theme_preset();
                        let next_preset = cur_preset.next();
                        let theme_icon = if cur_preset.is_dark() { "☀" } else { "🎨" };
                        let theme_tip = format!(
                            "Giao diện hiện tại: {} — Bấm để đổi sang {}",
                            cur_preset.label(),
                            next_preset.label()
                        );
                        if theme::nav_rail_button(ui, theme_icon, &theme_tip, false, 0, &p)
                            .clicked()
                        {
                            self.set_theme_preset(ctx, next_preset);
                            self.status_banner =
                                format!("Đã đổi giao diện: {}", next_preset.label());
                            let _ = self
                                .worker
                                .cmd_tx
                                .send(UiCommand::SaveConfig(Box::new(self.config.clone())));
                        }

                        if self.logged_in {
                            ui.add_space(4.0);
                            if theme::nav_rail_button(
                                ui,
                                "↻",
                                "Đồng bộ lại bạn bè & nhóm",
                                false,
                                0,
                                &p,
                            )
                            .clicked()
                            {
                                let _ = self.worker.cmd_tx.send(UiCommand::RefreshDirectory);
                            }
                        }
                    });
                });
            });
    }

    fn render_login_screen(&mut self, ctx: &egui::Context) {
        let p = self.palette;
        let canvas = Frame::new().fill(p.chat_bg);
        egui::CentralPanel::default().frame(canvas).show(ctx, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(48.0);
                Frame::new()
                    .fill(p.surface_bg)
                    .stroke(Stroke::new(1.0_f32, p.border))
                    .corner_radius(CornerRadius::same(16))
                    .inner_margin(Margin::same(28))
                    .show(ui, |ui| {
                        ui.set_max_width(380.0);
                        ui.vertical_centered(|ui| {
                            ui.label(
                                RichText::new("ZaloBT")
                                    .size(28.0)
                                    .strong()
                                    .color(p.accent),
                            );
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new("Đăng nhập bằng mã QR")
                                    .size(16.0)
                                    .strong()
                                    .color(p.text_primary),
                            );
                            ui.add_space(6.0);
                            let qr_sub = if self.config.desktop.personal_tagline.trim().is_empty() {
                                "Bản cá nhân siêu nhẹ • Bảo vệ phiên DPAPI • Lưu trữ E2EE"
                            } else {
                                self.config.desktop.personal_tagline.trim()
                            };
                            ui.label(RichText::new(qr_sub).small().color(p.text_muted));
                            ui.add_space(20.0);

                            let btn = Button::new(
                                RichText::new("Tạo mã QR đăng nhập")
                                    .size(14.5)
                                    .strong()
                                    .color(Color32::WHITE),
                            )
                            .fill(p.accent)
                            .corner_radius(CornerRadius::same(10))
                            .min_size(Vec2::new(220.0, 38.0));

                            if ui.add(btn).clicked() {
                                let _ = self.worker.cmd_tx.send(UiCommand::RequestQr);
                            }

                            ui.add_space(18.0);
                            if let Some((width, ref modules)) = self.qr_matrix {
                                Frame::new()
                                    .fill(Color32::WHITE)
                                    .stroke(Stroke::new(1.0_f32, p.border))
                                    .corner_radius(CornerRadius::same(12))
                                    .inner_margin(Margin::same(10))
                                    .show(ui, |ui| {
                                        draw_qr_matrix(ui, width, modules, 236.0);
                                    });
                                ui.add_space(10.0);
                                ui.label(
                                    RichText::new("Mở Zalo trên điện thoại → Quét QR → Đăng nhập")
                                        .small()
                                        .color(p.text_secondary),
                                );
                            }

                            ui.add_space(14.0);
                            ui.label(RichText::new(&self.status_banner).color(p.text_secondary));
                            if let Some(ref err) = self.error_banner {
                                ui.add_space(6.0);
                                ui.label(RichText::new(err).color(p.badge_red));
                            }
                        });
                    });
            });
        });
    }

    fn render_chat_view(&mut self, ctx: &egui::Context) {
        let p = self.palette;

        // 1. Conversation Sidebar (collapsible via Ctrl+B or ◀ button)
        if self.config.desktop.sidebar_collapsed {
            let mini_frame = Frame::new()
                .fill(p.sidebar_bg)
                .stroke(Stroke::new(1.0_f32, p.border))
                .inner_margin(Margin::symmetric(2, 10));
            egui::SidePanel::left("conversation_sidebar_mini")
                .exact_width(30.0)
                .resizable(false)
                .frame(mini_frame)
                .show(ctx, |ui| {
                    ui.vertical_centered(|ui| {
                        if ui
                            .add(
                                Button::new(RichText::new("▶").size(12.0).color(p.text_primary))
                                    .fill(p.input_bg)
                                    .corner_radius(CornerRadius::same(6))
                                    .min_size(Vec2::splat(22.0)),
                            )
                            .on_hover_text("Mở rộng danh sách hội thoại (Ctrl+B)")
                            .clicked()
                        {
                            self.config.desktop.sidebar_collapsed = false;
                            let _ = self
                                .worker
                                .cmd_tx
                                .send(UiCommand::SaveConfig(Box::new(self.config.clone())));
                        }
                        ui.add_space(10.0);
                        if ui
                            .add(
                                Button::new(RichText::new("🔍").size(12.0))
                                    .fill(Color32::TRANSPARENT)
                                    .frame(false),
                            )
                            .on_hover_text("Nhảy nhanh tới hội thoại (Ctrl+K)")
                            .clicked()
                        {
                            self.show_quick_switcher = true;
                            self.quick_switcher_query.clear();
                            self.quick_switcher_idx = 0;
                            self.quick_switcher_just_opened = true;
                        }
                    });
                });
        } else {
            let sidebar_frame = Frame::new()
                .fill(p.sidebar_bg)
                .stroke(Stroke::new(1.0_f32, p.border))
                .inner_margin(Margin::same(0));

            egui::SidePanel::left("conversation_sidebar")
                .resizable(true)
                .default_width(320.0)
                .min_width(250.0)
                .max_width(440.0)
                .frame(sidebar_frame)
                .show(ctx, |ui| {
                    Frame::new()
                        .inner_margin(Margin::symmetric(12, 10))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new("Tin nhắn")
                                        .size(17.0)
                                        .strong()
                                        .color(p.text_primary),
                                );
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if ui
                                        .add(
                                            Button::new(
                                                RichText::new("◀").size(11.0).color(p.text_secondary),
                                            )
                                            .fill(p.input_bg)
                                            .corner_radius(CornerRadius::same(6))
                                            .min_size(Vec2::splat(22.0)),
                                        )
                                        .on_hover_text("Thu gọn danh sách chat (Ctrl+B)")
                                        .clicked()
                                    {
                                        self.config.desktop.sidebar_collapsed = true;
                                        let _ = self.worker.cmd_tx.send(UiCommand::SaveConfig(
                                            Box::new(self.config.clone()),
                                        ));
                                    }
                                    let compact_lbl = if self.config.desktop.compact_mode {
                                        "Gọn"
                                    } else {
                                        "Đều"
                                    };
                                    if ui
                                        .add(
                                            Button::new(
                                                RichText::new(compact_lbl).size(10.5).color(
                                                    if self.config.desktop.compact_mode {
                                                        Color32::WHITE
                                                    } else {
                                                        p.text_secondary
                                                    },
                                                ),
                                            )
                                            .fill(if self.config.desktop.compact_mode {
                                                p.accent
                                            } else {
                                                p.input_bg
                                            })
                                            .corner_radius(CornerRadius::same(6))
                                            .min_size(Vec2::new(34.0, 22.0)),
                                        )
                                        .on_hover_text(
                                            "Chuyển mật độ hiển thị: Gọn (Compact) / Thoải mái",
                                        )
                                        .clicked()
                                    {
                                        self.config.desktop.compact_mode =
                                            !self.config.desktop.compact_mode;
                                        let _ = self.worker.cmd_tx.send(UiCommand::SaveConfig(
                                            Box::new(self.config.clone()),
                                        ));
                                    }
                                    let (st_txt, st_col) = match &self.ws_status {
                                        LinkStatus::Online => ("Trực tuyến", p.online_green),
                                        LinkStatus::Connecting => ("Kết nối...", p.warn_amber),
                                        LinkStatus::Reconnecting { .. } => {
                                            ("Kết nối lại", p.warn_amber)
                                        }
                                        LinkStatus::AuthRejected { .. } => {
                                            ("Hết phiên", p.badge_red)
                                        }
                                    };
                                    ui.label(
                                        RichText::new(format!("● {st_txt}")).small().color(st_col),
                                    );
                                });
                            });

                            ui.add_space(7.0);
                            Frame::new()
                                .fill(p.input_bg)
                                .corner_radius(CornerRadius::same(18))
                                .inner_margin(Margin::symmetric(12, 6))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.label(RichText::new("🔍").color(p.text_muted));
                                        let resp = ui.add(
                                            TextEdit::singleline(&mut self.search_query)
                                                .id(Id::new("sidebar_search_input"))
                                                .frame(false)
                                                .desired_width(ui.available_width())
                                                .hint_text("Tìm bạn, nhóm, My Documents (Ctrl+K)..."),
                                        );
                                        if resp.changed() {
                                            if self.search_query.trim().is_empty() {
                                                self.search_results.clear();
                                            } else {
                                                let _ = self.worker.cmd_tx.send(
                                                    UiCommand::SearchMessages(
                                                        self.search_query.clone(),
                                                    ),
                                                );
                                            }
                                        }
                                    });
                                });

                            ui.add_space(7.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                self.filter_pill(ui, ThreadFilter::All, "Tất cả", &p);
                                let unread_lbl = if self.store_stats.total_unread > 0 {
                                    format!("Chưa đọc ({})", self.store_stats.total_unread)
                                } else {
                                    "Chưa đọc".into()
                                };
                                self.filter_pill(ui, ThreadFilter::Unread, &unread_lbl, &p);
                                self.filter_pill(ui, ThreadFilter::Groups, "Nhóm", &p);
                                self.filter_pill(ui, ThreadFilter::Mentions, "@Nhắc tên", &p);
                            });
                        });

                    ui.separator();

                    let mut select_id: Option<String> = None;
                    let mut thread_cmds: Vec<UiCommand> = Vec::new();
                    let mut avatar_requests: Vec<(String, String)> = Vec::new();
                    let mut sidebar_emoji_reqs: Vec<String> = Vec::new();
                    let own_folded = fold_vietnamese(self.friendly_own_name());
                    let compact = self.config.desktop.compact_mode;

                    egui::ScrollArea::vertical()
                        .id_salt("thread_list_scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = if compact { 1.0 } else { 2.0 };
                            let query_trimmed = self.search_query.trim();

                            if !query_trimmed.is_empty() {
                                let folded_q = fold_vietnamese(query_trimmed);
                                let matched_threads: Vec<&ThreadRecord> = self
                                    .threads
                                    .iter()
                                    .filter(|t| {
                                        thread_matches_query(t, &self.send2me_id, &folded_q)
                                    })
                                    .take(25)
                                    .collect();

                                Frame::new()
                                    .inner_margin(Margin::symmetric(12, 6))
                                    .show(ui, |ui| {
                                        ui.label(
                                            RichText::new(format!(
                                                "Bạn bè & Nhóm ({})",
                                                matched_threads.len()
                                            ))
                                            .small()
                                            .strong()
                                            .color(p.text_muted),
                                        );
                                    });
                                for t in matched_threads {
                                    if let Some(ref url) = t.avatar {
                                        avatar_requests.push((t.id.clone(), url.clone()));
                                    }
                                    let is_sel =
                                        self.selected_thread.as_deref() == Some(t.id.as_str());
                                    let peer_is_onl = !t.is_group
                                        && self
                                            .peer_online
                                            .get(&t.id)
                                            .map(|(onl, _, _)| *onl)
                                            .unwrap_or(false);
                                    let resp = draw_thread_card(
                                        ui,
                                        t,
                                        is_sel,
                                        compact,
                                        self.avatars.peek(&t.id),
                                        None,
                                        peer_is_onl,
                                        &self.emoji_textures,
                                        &mut sidebar_emoji_reqs,
                                        &p,
                                    );
                                    if resp.clicked() {
                                        select_id = Some(t.id.clone());
                                    }
                                    attach_thread_context_menu(&resp, t, &mut thread_cmds);
                                }

                                Frame::new()
                                    .inner_margin(Margin::symmetric(12, 8))
                                    .show(ui, |ui| {
                                        ui.label(
                                            RichText::new(format!(
                                                "Tin nhắn khớp FTS5 ({})",
                                                self.search_results.len()
                                            ))
                                            .small()
                                            .strong()
                                            .color(p.text_muted),
                                        );
                                    });
                                for hit in &self.search_results {
                                    Frame::new()
                                        .inner_margin(Margin::symmetric(12, 4))
                                        .show(ui, |ui| {
                                            let resp = ui.add(
                                                Button::new(
                                                    RichText::new(format!(
                                                        "{}\n{}",
                                                        hit.sender_name,
                                                        truncate_chars(&hit.content, 52)
                                                    ))
                                                    .size(13.0),
                                                )
                                                .fill(Color32::TRANSPARENT)
                                                .frame(false),
                                            );
                                            if resp.clicked() {
                                                select_id = Some(hit.thread_id.clone());
                                            }
                                        });
                                }
                            } else {
                                let mut shown = 0usize;
                                for thread in &self.threads {
                                    match self.filter {
                                        ThreadFilter::Groups if !thread.is_group => continue,
                                        ThreadFilter::Unread if thread.unread_count <= 0 => {
                                            continue
                                        }
                                        ThreadFilter::Mentions
                                            if !thread_has_mention(thread, &own_folded) =>
                                        {
                                            continue
                                        }
                                        _ => {}
                                    }
                                    shown += 1;
                                    let is_sel = self.selected_thread.as_deref()
                                        == Some(thread.id.as_str());
                                    let typing_preview = self
                                        .typing_peers
                                        .get(&thread.id)
                                        .filter(|(_, exp)| *exp > Instant::now())
                                        .map(|(who, _)| {
                                            if thread.is_group {
                                                format!("✏ {who} đang soạn tin...")
                                            } else {
                                                "✏ Đang soạn tin...".to_string()
                                            }
                                        })
                                        .or_else(|| {
                                            if is_sel {
                                                None
                                            } else {
                                                self.drafts.get(&thread.id).map(|d| {
                                                    format!("📝 [Nháp] {}", d.trim().replace('\n', " "))
                                                })
                                            }
                                        });
                                    let peer_is_onl = !thread.is_group
                                        && self
                                            .peer_online
                                            .get(&thread.id)
                                            .map(|(onl, _, _)| *onl)
                                            .unwrap_or(false);
                                    let resp = draw_thread_card(
                                        ui,
                                        thread,
                                        is_sel,
                                        compact,
                                        self.avatars.peek(&thread.id),
                                        typing_preview.as_deref(),
                                        peer_is_onl,
                                        &self.emoji_textures,
                                        &mut sidebar_emoji_reqs,
                                        &p,
                                    );
                                    // Viewport-culled lazy avatar loading for ALL threads (no 45-row cap!)
                                    if ui.is_rect_visible(resp.rect) {
                                        if let Some(ref url) = thread.avatar {
                                            avatar_requests.push((thread.id.clone(), url.clone()));
                                        }
                                    }
                                    if resp.clicked() {
                                        select_id = Some(thread.id.clone());
                                    }
                                    attach_thread_context_menu(&resp, thread, &mut thread_cmds);
                                }
                                if shown == 0 {
                                    ui.add_space(36.0);
                                    ui.vertical_centered(|ui| {
                                        ui.label(
                                            RichText::new("Chưa có hội thoại nào trong mục này")
                                                .color(p.text_muted),
                                        );
                                    });
                                }
                            }
                        });

                    for (id, url) in avatar_requests {
                        self.request_avatar_if_needed(&id, Some(&url));
                    }
                    for cp in sidebar_emoji_reqs {
                        self.ensure_emoji_requested(&cp);
                    }
                    for cmd in thread_cmds {
                        let _ = self.worker.cmd_tx.send(cmd);
                    }
                    if let Some(tid) = select_id {
                        self.select_thread(tid);
                        if !self.search_query.is_empty() {
                            self.search_query.clear();
                            self.search_results.clear();
                        }
                    }
                });
        }

        // 2. Collapsible Right Info Drawer (Thread Photos / Files / Links)
        if self.show_info_drawer {
            if let Some(tid) = self.selected_thread.clone() {
                self.render_info_drawer(ctx, &tid);
            }
        }

        // 3. Main Chat Panel
        let chat_frame = Frame::new().fill(p.chat_bg).inner_margin(Margin::same(0));
        egui::CentralPanel::default()
            .frame(chat_frame)
            .show(ctx, |ui| {
                // Prominent Session Kicked / Expired Banner (visible whether a thread is selected or not)
                if let LinkStatus::AuthRejected { code } = self.ws_status {
                    let banner_frame = Frame::new()
                        .fill(if p.dark {
                            Color32::from_rgb(86, 22, 28)
                        } else {
                            Color32::from_rgb(254, 226, 226)
                        })
                        .stroke(Stroke::new(1.0_f32, p.badge_red))
                        .inner_margin(Margin::symmetric(16, 10));
                    egui::TopBottomPanel::top("session_expired_banner")
                        .frame(banner_frame)
                        .show_inside(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new(format!("⚠ {}", session_expired_reason_vi(code)))
                                        .strong()
                                        .color(if p.dark {
                                            Color32::from_rgb(254, 202, 202)
                                        } else {
                                            Color32::from_rgb(153, 27, 27)
                                        }),
                                );
                                ui.add_space(8.0);
                                let relogin_btn = Button::new(
                                    RichText::new("🔑 Đăng nhập lại bằng QR")
                                        .strong()
                                        .color(Color32::WHITE),
                                )
                                .fill(p.badge_red)
                                .corner_radius(CornerRadius::same(8));
                                if ui.add(relogin_btn).clicked() {
                                    let _ = self.worker.cmd_tx.send(UiCommand::ReLoginQr);
                                }
                                let retry_btn = Button::new(
                                    RichText::new("↻ Kiểm tra lại").color(p.text_primary),
                                )
                                .fill(p.surface_bg)
                                .corner_radius(CornerRadius::same(8));
                                if ui.add(retry_btn).clicked() {
                                    let _ = self.worker.cmd_tx.send(UiCommand::CheckSession);
                                }
                            });
                        });
                }

                let Some(tid) = self.selected_thread.clone() else {
                    let chat_wp_active =
                        self.config.desktop.wallpaper_on_chat && self.wallpaper_tex.is_some();
                    if chat_wp_active {
                        if let Some(ref tex) = self.wallpaper_tex {
                            wallpaper::paint_wallpaper(
                                ui.painter(),
                                ui.max_rect(),
                                tex,
                                self.wallpaper_ambient_tex.as_ref(),
                                &p,
                                self.config.desktop.wallpaper_fit,
                                self.config.desktop.wallpaper_position,
                                self.config.desktop.wallpaper_opacity,
                            );
                        }
                    }
                    ui.vertical_centered(|ui| {
                        ui.add_space(110.0);
                        let welcome_frame = if chat_wp_active {
                            Frame::new()
                                .fill(wallpaper::frosted_surface(
                                    p.surface_bg,
                                    true,
                                    self.config.desktop.wallpaper_card_alpha,
                                ))
                                .stroke(Stroke::new(1.0_f32, p.border))
                                .corner_radius(CornerRadius::same(16))
                                .inner_margin(Margin::symmetric(28, 22))
                        } else {
                            Frame::NONE
                        };
                        welcome_frame.show(ui, |ui| {
                            ui.vertical_centered(|ui| {
                                ui.label(
                                    RichText::new("Chào mừng đến với ZaloBT")
                                        .size(23.0)
                                        .strong()
                                        .color(p.accent),
                                );
                                if !self.config.desktop.personal_tagline.trim().is_empty() {
                                    ui.add_space(4.0);
                                    ui.label(
                                        RichText::new(self.config.desktop.personal_tagline.trim())
                                            .italics()
                                            .color(p.text_secondary),
                                    );
                                }
                                ui.add_space(8.0);
                                ui.label(
                                    RichText::new(
                                        "Chọn một cuộc trò chuyện bên trái để bắt đầu nhắn tin (Ctrl+K để tìm nhanh).",
                                    )
                                    .color(p.text_secondary),
                                );
                                ui.add_space(14.0);
                                if ui
                                    .add(
                                        Button::new(
                                            RichText::new("🖼 Chọn / chỉnh ảnh nền mờ nhẹ")
                                                .small()
                                                .color(p.text_primary),
                                        )
                                        .fill(p.input_bg)
                                        .stroke(Stroke::new(1.0_f32, p.border))
                                        .corner_radius(CornerRadius::same(8)),
                                    )
                                    .clicked()
                                {
                                    self.show_wallpaper_popover = !self.show_wallpaper_popover;
                                }
                                ui.add_space(10.0);
                                if !self.status_banner.is_empty() {
                                    ui.label(
                                        RichText::new(&self.status_banner)
                                            .small()
                                            .color(p.text_muted),
                                    );
                                }
                                if let Some(ref err) = self.error_banner {
                                    ui.add_space(8.0);
                                    Frame::new()
                                        .fill(Color32::from_rgba_unmultiplied(239, 68, 68, 28))
                                        .stroke(Stroke::new(1.0_f32, p.badge_red))
                                        .corner_radius(CornerRadius::same(8))
                                        .inner_margin(Margin::symmetric(14, 8))
                                        .show(ui, |ui| {
                                            ui.label(RichText::new(err).color(p.badge_red));
                                        });
                                }
                            });
                        });
                    });
                    return;
                };

                let thread_meta = self.threads.iter().find(|t| t.id == tid).cloned();
                let is_group = thread_meta.as_ref().map(|t| t.is_group).unwrap_or(false);
                let is_muted = thread_meta.as_ref().map(|t| t.is_muted).unwrap_or(false);
                let is_pinned = thread_meta.as_ref().map(|t| t.is_pinned).unwrap_or(false);
                let thread_title = thread_meta
                    .as_ref()
                    .map(|t| t.name.clone())
                    .unwrap_or_else(|| tid.clone());
                let thread_avatar_url = thread_meta.as_ref().and_then(|t| t.avatar.clone());
                self.request_avatar_if_needed(&tid, thread_avatar_url.as_deref());
                self.handle_clipboard_and_drop(ctx, &tid, is_group);

                // Periodically refresh 1-1 peer online status every 45s while viewing their chat
                if !is_group && matches!(self.ws_status, LinkStatus::Online) {
                    let needs_refresh = self
                        .peer_online
                        .get(&tid)
                        .map(|(_, _, ts)| ts.elapsed() >= Duration::from_secs(45))
                        .unwrap_or(false);
                    if needs_refresh {
                        if let Some(entry) = self.peer_online.get_mut(&tid) {
                            entry.2 = Instant::now();
                        }
                        let _ = self
                            .worker
                            .cmd_tx
                            .send(UiCommand::QueryPeerOnline(tid.clone()));
                    }
                }
                let peer_online_info: Option<(bool, String)> = if !is_group {
                    self.peer_online
                        .get(&tid)
                        .map(|(onl, lbl, _)| (*onl, lbl.clone()))
                } else {
                    None
                };

                // Thread Header (62px)
                let header_frame = Frame::new()
                    .fill(p.surface_bg)
                    .stroke(Stroke::new(1.0_f32, p.border))
                    .inner_margin(Margin::symmetric(16, 10));
                egui::TopBottomPanel::top("chat_header")
                    .frame(header_frame)
                    .show_inside(ui, |ui| {
                        let mut header_emoji_reqs: Vec<String> = Vec::new();
                        ui.horizontal(|ui| {
                            let (ava_r, _) =
                                ui.allocate_exact_size(Vec2::splat(40.0), Sense::hover());
                            theme::draw_avatar(
                                ui,
                                ava_r.center(),
                                19.0,
                                &tid,
                                &thread_title,
                                is_group,
                                self.avatars.peek(&tid),
                                p.surface_bg,
                            );
                            if peer_online_info
                                .as_ref()
                                .map(|(onl, _)| *onl)
                                .unwrap_or(false)
                            {
                                let dot_pos =
                                    Pos2::new(ava_r.max.x - 5.0, ava_r.max.y - 5.0);
                                ui.painter().circle_filled(dot_pos, 6.2, p.surface_bg);
                                ui.painter().circle_filled(dot_pos, 4.5, p.online_green);
                            }
                            ui.add_space(6.0);
                            ui.vertical(|ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 2.0;
                                    for seg in emoji::split_text_and_emojis(&thread_title) {
                                        match seg {
                                            TextSegment::Text(t) => {
                                                ui.label(
                                                    RichText::new(t)
                                                        .size(15.5)
                                                        .strong()
                                                        .color(p.text_primary),
                                                );
                                            }
                                            TextSegment::Emoji { raw, codepoint } => {
                                                if let Some(tex) = self.emoji_textures.get(&codepoint) {
                                                    ui.image((tex.id(), Vec2::splat(16.5)));
                                                } else {
                                                    header_emoji_reqs.push(codepoint);
                                                    ui.label(
                                                        RichText::new(raw)
                                                            .size(15.5)
                                                            .strong()
                                                            .color(p.text_primary),
                                                    );
                                                }
                                            }
                                        }
                                    }
                                    if is_pinned {
                                        ui.add_space(4.0);
                                        ui.label(RichText::new("📌").small().color(p.accent));
                                    }
                                    if is_muted {
                                        ui.add_space(2.0);
                                        ui.label(RichText::new("🔕").small().color(p.text_muted));
                                    }
                                });
                                let active_typing = self
                                    .typing_peers
                                    .get(&tid)
                                    .filter(|(_, exp)| *exp > Instant::now())
                                    .map(|(who, _)| {
                                        let dots = match ((ui.input(|i| i.time) * 2.5) as usize) % 3 {
                                            0 => ".",
                                            1 => "..",
                                            _ => "...",
                                        };
                                        if is_group {
                                            format!("✏ {who} đang soạn tin{dots}")
                                        } else {
                                            format!("✏ Đang soạn tin{dots}")
                                        }
                                    });
                                if let Some(ref typing_str) = active_typing {
                                    ui.label(
                                        RichText::new(typing_str)
                                            .small()
                                            .italics()
                                            .color(p.accent),
                                    );
                                } else if let Some((true, ref lbl)) = peer_online_info {
                                    let text = if lbl.is_empty() {
                                        "● Đang hoạt động".to_string()
                                    } else {
                                        format!("● {lbl}")
                                    };
                                    ui.label(
                                        RichText::new(text)
                                            .small()
                                            .strong()
                                            .color(p.online_green),
                                    );
                                } else if let Some((false, ref lbl)) = peer_online_info {
                                    if !lbl.is_empty() {
                                        ui.label(
                                            RichText::new(lbl)
                                                .small()
                                                .color(p.text_secondary),
                                        );
                                    } else {
                                        ui.label(
                                            RichText::new("Trò chuyện cá nhân")
                                                .small()
                                                .color(p.text_muted),
                                        );
                                    }
                                } else {
                                    let sub = if is_group {
                                        "Nhóm trò chuyện"
                                    } else {
                                        "Trò chuyện cá nhân"
                                    };
                                    ui.label(RichText::new(sub).small().color(p.text_muted));
                                }
                            });
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let wp_btn = Button::new(
                                    RichText::new("🖼").size(13.0).color(
                                        if self.show_wallpaper_popover {
                                            Color32::WHITE
                                        } else {
                                            p.text_primary
                                        },
                                    ),
                                )
                                .fill(if self.show_wallpaper_popover {
                                    p.accent
                                } else {
                                    p.input_bg
                                })
                                .corner_radius(CornerRadius::same(8));
                                if ui
                                    .add(wp_btn)
                                    .on_hover_text("Ảnh nền mờ nhẹ (Cửa sổ Chat & Dashboard)")
                                    .clicked()
                                {
                                    self.show_wallpaper_popover = !self.show_wallpaper_popover;
                                }

                                let find_btn = Button::new(
                                    RichText::new("🔍").size(13.0).color(
                                        if self.in_chat_search_open {
                                            Color32::WHITE
                                        } else {
                                            p.text_primary
                                        },
                                    ),
                                )
                                .fill(if self.in_chat_search_open {
                                    p.accent
                                } else {
                                    p.input_bg
                                })
                                .corner_radius(CornerRadius::same(8));
                                if ui
                                    .add(find_btn)
                                    .on_hover_text("Tìm trong cuộc trò chuyện (Ctrl+F)")
                                    .clicked()
                                {
                                    self.in_chat_search_open = !self.in_chat_search_open;
                                    if self.in_chat_search_open {
                                        self.in_chat_search_just_opened = true;
                                    } else {
                                        self.in_chat_search_query.clear();
                                        self.scroll_to_msg_id = None;
                                    }
                                }

                                // Info drawer toggle (Photos / Files / Links)
                                let info_btn = Button::new(
                                    RichText::new("ℹ Kho Ảnh & Tệp").size(12.5).color(
                                        if self.show_info_drawer {
                                            Color32::WHITE
                                        } else {
                                            p.text_primary
                                        },
                                    ),
                                )
                                .fill(if self.show_info_drawer {
                                    p.accent
                                } else {
                                    p.input_bg
                                })
                                .corner_radius(CornerRadius::same(8));
                                if ui.add(info_btn).clicked() {
                                    self.show_info_drawer = !self.show_info_drawer;
                                    if self.show_info_drawer {
                                        let _ = self
                                            .worker
                                            .cmd_tx
                                            .send(UiCommand::LoadThreadMedia(tid.clone()));
                                    }
                                }

                                if ui
                                    .add(
                                        Button::new(
                                            RichText::new("⬆ Tải thêm tin cũ").size(12.5),
                                        )
                                        .corner_radius(CornerRadius::same(8)),
                                    )
                                    .clicked()
                                {
                                    let _ = self.worker.cmd_tx.send(UiCommand::LoadOlderHistory {
                                        thread_id: tid.clone(),
                                        is_group,
                                        current_limit: self.messages_limit,
                                    });
                                    self.messages_limit = self.messages_limit.saturating_add(200).min(5000);
                                }

                                let can_sync_one = matches!(self.ws_status, LinkStatus::Online)
                                    && !self.phone_sync_progress.running;
                                if ui
                                    .add_enabled(
                                        can_sync_one,
                                        Button::new(
                                            RichText::new("📱 Đồng bộ iPhone").size(12.5),
                                        )
                                        .corner_radius(CornerRadius::same(8)),
                                    )
                                    .on_hover_text(
                                        "Kéo trực tiếp lịch sử hội thoại này từ Zalo trên iPhone (chỉ mất vài giây)",
                                    )
                                    .clicked()
                                {
                                    self.phone_sync_progress.running = true;
                                    self.phone_sync_progress.progress = 0.08;
                                    self.phone_sync_progress.status = format!(
                                        "⏳ Đang chuẩn bị đồng bộ '{thread_title}' từ iPhone..."
                                    );
                                    let _ = self.worker.cmd_tx.send(
                                        UiCommand::StartSingleThreadPhoneSync {
                                            thread_id: tid.clone(),
                                            is_group,
                                            name: thread_title.clone(),
                                        },
                                    );
                                }
                            });
                        });
                        for cp in header_emoji_reqs {
                            self.ensure_emoji_requested(&cp);
                        }
                    });

                // Lightweight In-Chat Search Bar (Ctrl+F — searches in-RAM messages with 0 SQLite/network cost)
                if self.in_chat_search_open {
                    let folded_chat_q = fold_vietnamese(self.in_chat_search_query.trim());
                    let match_ids: Vec<String> = if folded_chat_q.is_empty() {
                        Vec::new()
                    } else {
                        self.messages
                            .iter()
                            .filter(|m| {
                                m.thread_id == tid
                                    && (fold_vietnamese(&m.content).contains(&folded_chat_q)
                                        || fold_vietnamese(&m.sender_name).contains(&folded_chat_q))
                            })
                            .map(|m| m.msg_id.clone())
                            .collect()
                    };
                    if !match_ids.is_empty() && self.in_chat_search_idx >= match_ids.len() {
                        self.in_chat_search_idx = match_ids.len() - 1;
                    }
                    let search_bar_frame = Frame::new()
                        .fill(p.surface_bg)
                        .stroke(Stroke::new(1.0_f32, p.accent.gamma_multiply(0.45)))
                        .inner_margin(Margin::symmetric(14, 6));
                    egui::TopBottomPanel::top("in_chat_search_bar")
                        .frame(search_bar_frame)
                        .show_inside(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("🔍 Tìm trong chat:").small().color(p.text_secondary));
                                let resp = ui.add(
                                    TextEdit::singleline(&mut self.in_chat_search_query)
                                        .id(Id::new("in_chat_search_input"))
                                        .desired_width(240.0)
                                        .hint_text("Nhập từ khóa (không cần dấu)..."),
                                );
                                if self.in_chat_search_just_opened {
                                    resp.request_focus();
                                    self.in_chat_search_just_opened = false;
                                }
                                if resp.changed() {
                                    self.in_chat_search_idx = match_ids.len().saturating_sub(1);
                                    self.scroll_to_msg_id =
                                        match_ids.get(self.in_chat_search_idx).cloned();
                                    self.force_scroll_bottom = false;
                                    self.near_bottom = false;
                                }
                                if !match_ids.is_empty() {
                                    ui.label(
                                        RichText::new(format!(
                                            "{} / {}",
                                            self.in_chat_search_idx + 1,
                                            match_ids.len()
                                        ))
                                        .small()
                                        .strong()
                                        .color(p.accent),
                                    );
                                    if ui.small_button("↑").on_hover_text("Kết quả cũ hơn").clicked() {
                                        self.in_chat_search_idx = if self.in_chat_search_idx == 0 {
                                            match_ids.len() - 1
                                        } else {
                                            self.in_chat_search_idx - 1
                                        };
                                        self.scroll_to_msg_id =
                                            match_ids.get(self.in_chat_search_idx).cloned();
                                        self.force_scroll_bottom = false;
                                        self.near_bottom = false;
                                    }
                                    if ui.small_button("↓").on_hover_text("Kết quả mới hơn").clicked() {
                                        self.in_chat_search_idx =
                                            (self.in_chat_search_idx + 1) % match_ids.len();
                                        self.scroll_to_msg_id =
                                            match_ids.get(self.in_chat_search_idx).cloned();
                                        self.force_scroll_bottom = false;
                                        self.near_bottom = false;
                                    }
                                } else if !folded_chat_q.is_empty() {
                                    ui.label(
                                        RichText::new("0 kết quả")
                                            .small()
                                            .color(p.text_muted),
                                    );
                                }
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if ui.small_button("✕").on_hover_text("Đóng (Esc)").clicked() {
                                        self.in_chat_search_open = false;
                                        self.in_chat_search_query.clear();
                                        self.scroll_to_msg_id = None;
                                    }
                                });
                            });
                        });
                }

                // Live compact Phone Sync progress bar directly inside Chat view while syncing
                if self.phone_sync_progress.running {
                    let sync_frame = Frame::new()
                        .fill(p.input_bg)
                        .stroke(Stroke::new(1.0_f32, p.accent.gamma_multiply(0.35)))
                        .inner_margin(Margin::symmetric(14, 6));
                    egui::TopBottomPanel::top("chat_phone_sync_bar")
                        .frame(sync_frame)
                        .show_inside(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::ProgressBar::new(self.phone_sync_progress.progress)
                                        .desired_width(110.0)
                                        .show_percentage()
                                        .animate(true),
                                );
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&self.phone_sync_progress.status)
                                            .small()
                                            .color(p.text_primary),
                                    )
                                    .truncate(),
                                );
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if ui
                                        .add(
                                            Button::new(
                                                RichText::new("⏹ Dừng")
                                                    .small()
                                                    .color(Color32::WHITE),
                                            )
                                            .fill(p.badge_red),
                                        )
                                        .clicked()
                                    {
                                        let _ = self
                                            .worker
                                            .cmd_tx
                                            .send(UiCommand::CancelPhoneSync);
                                    }
                                });
                            });
                        });
                }

                // Optional Pinned Message Banner right below thread header
                if let Some((pin_sender, pin_preview)) = self.pinned_banners.get(&tid).cloned() {
                    let mut dismiss_pin = false;
                    let pin_frame = Frame::new()
                        .fill(if p.dark {
                            Color32::from_rgb(24, 38, 58)
                        } else {
                            Color32::from_rgb(239, 246, 255)
                        })
                        .stroke(Stroke::new(1.0_f32, p.accent.gamma_multiply(0.35)))
                        .inner_margin(Margin::symmetric(16, 6));
                    egui::TopBottomPanel::top("pinned_msg_banner")
                        .frame(pin_frame)
                        .show_inside(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("📌 Tin ghim:").small().strong().color(p.accent));
                                ui.label(
                                    RichText::new(format!(
                                        "{}: {}",
                                        pin_sender,
                                        truncate_chars(&pin_preview, 85)
                                    ))
                                    .small()
                                    .color(p.text_primary),
                                );
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if ui.small_button("✕").clicked() {
                                        dismiss_pin = true;
                                    }
                                });
                            });
                        });
                    if dismiss_pin {
                        self.pinned_banners.remove(&tid);
                    }
                }

                // Bottom Composer Panel
                let composer_frame = Frame::new()
                    .fill(p.surface_bg)
                    .stroke(Stroke::new(1.0_f32, p.border))
                    .inner_margin(Margin::symmetric(14, 10));
                egui::TopBottomPanel::bottom("chat_composer")
                    .frame(composer_frame)
                    .show_inside(ui, |ui| {
                        // Edit Message banner
                        if let Some(ref orig) = self.pending_edit.clone() {
                            let mut cancel_edit = false;
                            Frame::new()
                                .fill(p.input_bg)
                                .stroke(Stroke::new(1.0_f32, p.warn_amber))
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(Margin::symmetric(10, 6))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.vertical(|ui| {
                                            ui.label(
                                                RichText::new(
                                                    "✏ Đang sửa tin nhắn (thu hồi bản cũ & gửi bản mới)",
                                                )
                                                .small()
                                                .strong()
                                                .color(p.warn_amber),
                                            );
                                            ui.label(
                                                RichText::new(truncate_chars(&orig.content, 90))
                                                    .small()
                                                    .color(p.text_secondary),
                                            );
                                        });
                                        ui.with_layout(
                                            Layout::right_to_left(Align::Center),
                                            |ui| {
                                                if ui.small_button("✕").clicked() {
                                                    cancel_edit = true;
                                                }
                                            },
                                        );
                                    });
                                });
                            ui.add_space(6.0);
                            if cancel_edit {
                                self.pending_edit = None;
                                self.composer.clear();
                            }
                        }

                        // Reply / Quote preview bar
                        if let Some(ref q) = self.pending_reply.clone() {
                            let mut cancel_reply = false;
                            Frame::new()
                                .fill(p.input_bg)
                                .stroke(Stroke::new(1.0_f32, p.accent))
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(Margin::symmetric(10, 6))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.vertical(|ui| {
                                            ui.label(
                                                RichText::new(format!(
                                                    "↩ Đang trả lời {}",
                                                    q.sender_name
                                                ))
                                                .small()
                                                .strong()
                                                .color(p.accent),
                                            );
                                            ui.label(
                                                RichText::new(truncate_chars(&q.text, 90))
                                                    .small()
                                                    .color(p.text_secondary),
                                            );
                                        });
                                        ui.with_layout(
                                            Layout::right_to_left(Align::Center),
                                            |ui| {
                                                if ui.small_button("✕").clicked() {
                                                    cancel_reply = true;
                                                }
                                            },
                                        );
                                    });
                                });
                            ui.add_space(6.0);
                            if cancel_reply {
                                self.pending_reply = None;
                            }
                        }

                        // Zalo-PC Staged Attachments Strip (Ctrl+V / Drag-Drop / Multi-Photo / File — waits for Enter or Gửi!)
                        if !self.pending_attachments.is_empty() {
                            let mut remove_idx: Option<usize> = None;
                            let mut clear_all = false;
                            let count = self.pending_attachments.len();
                            Frame::new()
                                .fill(p.input_bg)
                                .stroke(Stroke::new(1.0_f32, p.accent.gamma_multiply(0.45)))
                                .corner_radius(CornerRadius::same(10))
                                .inner_margin(Margin::symmetric(10, 8))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new(format!(
                                                "📎 Đính kèm {count} ảnh/tệp — nhấn Enter hoặc bấm Gửi (Esc hủy)"
                                            ))
                                            .small()
                                            .strong()
                                            .color(p.accent),
                                        );
                                        ui.with_layout(
                                            Layout::right_to_left(Align::Center),
                                            |ui| {
                                                if ui.small_button("✕ Xóa tất cả").clicked() {
                                                    clear_all = true;
                                                }
                                            },
                                        );
                                    });
                                    ui.add_space(6.0);
                                    egui::ScrollArea::horizontal()
                                        .id_salt("pending_attach_strip")
                                        .max_height(84.0)
                                        .show(ui, |ui| {
                                            ui.horizontal(|ui| {
                                                ui.spacing_mut().item_spacing.x = 8.0;
                                                for (idx, att) in
                                                    self.pending_attachments.iter().enumerate()
                                                {
                                                    match att {
                                                        PendingAttachment::Image {
                                                            filename,
                                                            width,
                                                            height,
                                                            bytes,
                                                            preview_tex,
                                                        } => {
                                                            let (tile_r, resp) = ui
                                                                .allocate_exact_size(
                                                                    Vec2::splat(72.0),
                                                                    Sense::hover(),
                                                                );
                                                            ui.painter().rect_filled(
                                                                tile_r,
                                                                CornerRadius::same(8),
                                                                p.surface_bg,
                                                            );
                                                            if let Some(tex) = preview_tex {
                                                                let uv = center_crop_square_uv(
                                                                    tex.size_vec2(),
                                                                );
                                                                ui.painter().image(
                                                                    tex.id(),
                                                                    tile_r,
                                                                    uv,
                                                                    Color32::WHITE,
                                                                );
                                                            }
                                                            ui.painter().rect_stroke(
                                                                tile_r,
                                                                CornerRadius::same(8),
                                                                Stroke::new(1.0_f32, p.border),
                                                                egui::StrokeKind::Inside,
                                                            );
                                                            let x_rect = Rect::from_center_size(
                                                                Pos2::new(
                                                                    tile_r.max.x - 10.0,
                                                                    tile_r.min.y + 10.0,
                                                                ),
                                                                Vec2::splat(17.0),
                                                            );
                                                            let x_resp = ui.interact(
                                                                x_rect,
                                                                ui.id().with(("rm_att", idx)),
                                                                Sense::click(),
                                                            );
                                                            ui.painter().circle_filled(
                                                                x_rect.center(),
                                                                8.5,
                                                                if x_resp.hovered() {
                                                                    p.badge_red
                                                                } else {
                                                                    Color32::from_black_alpha(180)
                                                                },
                                                            );
                                                            ui.painter().text(
                                                                x_rect.center(),
                                                                Align2::CENTER_CENTER,
                                                                "✕",
                                                                egui::FontId::proportional(10.0),
                                                                Color32::WHITE,
                                                            );
                                                            if x_resp.clicked() {
                                                                remove_idx = Some(idx);
                                                            }
                                                            resp.on_hover_text(format!(
                                                                "{filename} ({width}×{height}, {})",
                                                                format_bytes(bytes.len() as i64)
                                                            ));
                                                        }
                                                        PendingAttachment::File {
                                                            filename,
                                                            size_bytes,
                                                            ..
                                                        } => {
                                                            Frame::new()
                                                                .fill(p.surface_bg)
                                                                .stroke(Stroke::new(
                                                                    1.0_f32, p.border,
                                                                ))
                                                                .corner_radius(CornerRadius::same(8))
                                                                .inner_margin(Margin::symmetric(
                                                                    10, 6,
                                                                ))
                                                                .show(ui, |ui| {
                                                                    ui.horizontal(|ui| {
                                                                        ui.vertical(|ui| {
                                                                            ui.label(
                                                                                RichText::new(
                                                                                    format!(
                                                                                        "📄 {}",
                                                                                        truncate_chars(
                                                                                            filename,
                                                                                            22
                                                                                        )
                                                                                    ),
                                                                                )
                                                                                .small()
                                                                                .strong(),
                                                                            );
                                                                            ui.label(
                                                                                RichText::new(
                                                                                    format_bytes(
                                                                                        *size_bytes,
                                                                                    ),
                                                                                )
                                                                                .size(10.5)
                                                                                .color(p.text_muted),
                                                                            );
                                                                        });
                                                                        if ui
                                                                            .small_button("✕")
                                                                            .clicked()
                                                                        {
                                                                            remove_idx = Some(idx);
                                                                        }
                                                                    });
                                                                });
                                                        }
                                                    }
                                                }
                                            });
                                        });
                                });
                            ui.add_space(6.0);
                            if clear_all {
                                self.pending_attachments.clear();
                            } else if let Some(idx) = remove_idx {
                                if idx < self.pending_attachments.len() {
                                    self.pending_attachments.remove(idx);
                                }
                            }
                        }

                        // Compact toolbar row (Emoji/Sticker Popover / Multi-Photo / Multi-File / Group Poll / Scroll-to-Bottom)
                        ui.horizontal(|ui| {
                            let emoji_btn = Button::new(RichText::new("😊 Emoji / Sticker").size(12.5))
                                .fill(if self.show_emoji_picker {
                                    p.sidebar_selected
                                } else {
                                    p.input_bg
                                })
                                .corner_radius(CornerRadius::same(6));
                            let emoji_resp = ui
                                .add(emoji_btn)
                                .on_hover_text("Mở bảng Emoji màu & Sticker Zalo");
                            self.emoji_btn_anchor = Some(emoji_resp.rect.left_top());
                            if emoji_resp.clicked() {
                                self.show_emoji_picker = !self.show_emoji_picker;
                                if self.show_emoji_picker {
                                    self.emoji_picker_just_opened = true;
                                }
                                self.msg_menu = None;
                                if self.show_emoji_picker
                                    && self.picker_tab == PickerTab::Sticker
                                    && !self.sticker_initial_loaded
                                {
                                    self.trigger_sticker_search("Củ hành");
                                }
                            }

                            if ui
                                .add(
                                    Button::new(RichText::new("📷 Ảnh").size(12.5))
                                        .fill(p.input_bg)
                                        .corner_radius(CornerRadius::same(6)),
                                )
                                .on_hover_text("Chọn một hoặc nhiều ảnh (hoặc Ctrl+V dán Clipboard)")
                                .clicked()
                            {
                                if let Some(paths) = rfd::FileDialog::new()
                                    .add_filter("Hình ảnh", &["png", "jpg", "jpeg", "webp", "gif"])
                                    .pick_files()
                                {
                                    for path in paths {
                                        self.stage_path_attachment(ctx, path);
                                    }
                                    ctx.memory_mut(|m| {
                                        m.request_focus(Id::new("chat_composer_input"))
                                    });
                                }
                            }
                            if ui
                                .add(
                                    Button::new(RichText::new("📋 Dán ảnh").size(12.5))
                                        .fill(p.input_bg)
                                        .corner_radius(CornerRadius::same(6)),
                                )
                                .on_hover_text("Dán ảnh chụp màn hình hoặc tệp từ Clipboard (Ctrl+V)")
                                .clicked()
                                && self.try_paste_clipboard_media(ctx, true)
                            {
                                ctx.memory_mut(|m| {
                                    m.request_focus(Id::new("chat_composer_input"))
                                });
                            }
                            if ui
                                .add(
                                    Button::new(RichText::new("📎 Tệp").size(12.5))
                                        .fill(p.input_bg)
                                        .corner_radius(CornerRadius::same(6)),
                                )
                                .on_hover_text("Chọn một hoặc nhiều tệp (hoặc kéo thả vào cửa sổ)")
                                .clicked()
                            {
                                if let Some(paths) = rfd::FileDialog::new().pick_files() {
                                    for path in paths {
                                        self.stage_path_attachment(ctx, path);
                                    }
                                    ctx.memory_mut(|m| {
                                        m.request_focus(Id::new("chat_composer_input"))
                                    });
                                }
                            }
                            if is_group
                                && ui
                                    .add(
                                        Button::new(RichText::new("📊 Bình chọn").size(12.5))
                                            .fill(p.input_bg)
                                            .corner_radius(CornerRadius::same(6)),
                                    )
                                    .on_hover_text("Tạo bình chọn mới trong nhóm này")
                                    .clicked()
                            {
                                self.poll_question.clear();
                                self.poll_options = vec![String::new(), String::new()];
                                self.poll_allow_multi = true;
                                self.show_create_poll = true;
                            }

                            if !self.near_bottom {
                                let jump_btn = Button::new(
                                    RichText::new("⬇ Tin mới nhất")
                                        .size(12.0)
                                        .color(Color32::WHITE),
                                )
                                .fill(p.accent)
                                .corner_radius(CornerRadius::same(12));
                                if ui.add(jump_btn).clicked() {
                                    self.force_scroll_bottom = true;
                                    self.near_bottom = true;
                                }
                            }

                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if let Some(ref err) = self.error_banner {
                                    ui.label(RichText::new(err).small().color(p.badge_red));
                                } else if let Some((who, exp)) = self.typing_peers.get(&tid) {
                                    if *exp > Instant::now() {
                                        let dots = match ((ui.input(|i| i.time) * 2.5) as usize) % 3 {
                                            0 => ".",
                                            1 => "..",
                                            _ => "...",
                                        };
                                        let lbl = if is_group {
                                            format!("✏ {who} đang soạn tin{dots}")
                                        } else {
                                            format!("✏ Đang soạn tin{dots}")
                                        };
                                        ui.label(
                                            RichText::new(lbl)
                                                .small()
                                                .italics()
                                                .strong()
                                                .color(p.accent),
                                        );
                                    } else {
                                        let hint = if is_group {
                                            "Gõ @ nhắc tên • / mẫu nhanh • Ctrl+V dán ảnh • Enter gửi"
                                        } else {
                                            "Gõ / mẫu nhanh • Ctrl+V dán ảnh • Enter gửi • Shift+Enter xuống dòng"
                                        };
                                        ui.label(RichText::new(hint).small().color(p.text_muted));
                                    }
                                } else {
                                    let hint = if is_group {
                                        "Gõ @ nhắc tên • / mẫu nhanh • Ctrl+V dán ảnh • Enter gửi"
                                    } else {
                                        "Gõ / mẫu nhanh • Ctrl+V dán ảnh • Enter gửi • Shift+Enter xuống dòng"
                                    };
                                    ui.label(RichText::new(hint).small().color(p.text_muted));
                                }
                            });
                        });

                        ui.add_space(6.0);

                        // Detect active `/` Quick Reply or `@` Mention autocomplete trigger
                        let composer_char_len = self.composer.chars().count();
                        let cur_cursor = self.composer_cursor_char.min(composer_char_len);
                        let slash_match = detect_slash_trigger(&self.composer, cur_cursor)
                            .filter(|(pos, _)| self.dismissed_trigger_pos != Some(*pos))
                            .and_then(|(start_char, query)| {
                                let q_fold = fold_vietnamese(query.trim());
                                let items: Vec<QuickReply> = self
                                    .config
                                    .desktop
                                    .quick_replies
                                    .iter()
                                    .filter(|qr| {
                                        if q_fold.is_empty() {
                                            return true;
                                        }
                                        fold_vietnamese(&qr.shortcut).contains(&q_fold)
                                            || fold_vietnamese(&qr.title).contains(&q_fold)
                                            || fold_vietnamese(&qr.content).contains(&q_fold)
                                    })
                                    .take(20)
                                    .cloned()
                                    .collect();
                                if items.is_empty() {
                                    None
                                } else {
                                    Some((start_char, cur_cursor, query, items))
                                }
                            });

                        let mention_match = if slash_match.is_none() && is_group {
                            detect_mention_trigger(&self.composer, cur_cursor, &self.composer_mentions)
                                .filter(|(pos, _)| self.dismissed_trigger_pos != Some(*pos))
                                .and_then(|(start_char, query)| {
                                    let q_fold = fold_vietnamese(query.trim());
                                    let mut candidates: Vec<(String, String, Option<String>, bool)> =
                                        Vec::new();
                                    // Always offer @All first when matching
                                    if q_fold.is_empty()
                                        || "all".contains(&q_fold)
                                        || "tat ca".contains(&q_fold)
                                        || "moi nguoi".contains(&q_fold)
                                    {
                                        candidates.push((
                                            "-1".into(),
                                            "All".into(),
                                            None,
                                            true,
                                        ));
                                    }
                                    let mut seen_uids: HashSet<String> = HashSet::new();
                                    if let Some(mems) = self.group_members.get(&tid) {
                                        for m in mems {
                                            if m.uid == self.uid || !seen_uids.insert(m.uid.clone())
                                            {
                                                continue;
                                            }
                                            if q_fold.is_empty()
                                                || fold_vietnamese(&m.name).contains(&q_fold)
                                            {
                                                candidates.push((
                                                    m.uid.clone(),
                                                    m.name.clone(),
                                                    m.avatar.clone(),
                                                    false,
                                                ));
                                            }
                                        }
                                    }
                                    // Fallback to recent speakers in loaded messages if group_members is still loading
                                    if seen_uids.is_empty() {
                                        for msg in self.messages.iter().rev() {
                                            if msg.is_self
                                                || msg.sender_id.is_empty()
                                                || msg.sender_id == self.uid
                                                || !msg.sender_id.bytes().all(|b| b.is_ascii_digit())
                                            {
                                                continue;
                                            }
                                            if !seen_uids.insert(msg.sender_id.clone()) {
                                                continue;
                                            }
                                            let best_name = if !msg.sender_name.trim().is_empty()
                                                && msg.sender_name != msg.sender_id
                                            {
                                                msg.sender_name.clone()
                                            } else {
                                                self.threads
                                                    .iter()
                                                    .find(|t| t.id == msg.sender_id)
                                                    .map(|t| t.name.clone())
                                                    .unwrap_or_else(|| msg.sender_id.clone())
                                            };
                                            if q_fold.is_empty()
                                                || fold_vietnamese(&best_name).contains(&q_fold)
                                            {
                                                candidates.push((
                                                    msg.sender_id.clone(),
                                                    best_name,
                                                    self.avatar_urls.get(&msg.sender_id).cloned(),
                                                    false,
                                                ));
                                            }
                                        }
                                    }
                                    candidates.truncate(25);
                                    if candidates.is_empty() {
                                        None
                                    } else {
                                        Some((start_char, cur_cursor, query, candidates))
                                    }
                                })
                        } else {
                            None
                        };

                        let popup_count = slash_match
                            .as_ref()
                            .map(|(_, _, _, v)| v.len())
                            .or_else(|| mention_match.as_ref().map(|(_, _, _, v)| v.len()))
                            .unwrap_or(0);
                        let popup_active = popup_count > 0;
                        if popup_active && self.popup_selected_idx >= popup_count {
                            self.popup_selected_idx = 0;
                        }

                        // Intercept ↑ / ↓ / Tab / Enter BEFORE TextEdit when popup is open
                        let mut accept_popup_idx: Option<usize> = None;
                        let mut popup_nav_moved = false;
                        let mut enter_without_shift = false;
                        if popup_active {
                            ui.input_mut(|i| {
                                if i.consume_key(egui::Modifiers::NONE, Key::ArrowDown) {
                                    self.popup_selected_idx =
                                        (self.popup_selected_idx + 1) % popup_count;
                                    popup_nav_moved = true;
                                } else if i.consume_key(egui::Modifiers::NONE, Key::ArrowUp) {
                                    self.popup_selected_idx = if self.popup_selected_idx == 0 {
                                        popup_count - 1
                                    } else {
                                        self.popup_selected_idx - 1
                                    };
                                    popup_nav_moved = true;
                                } else if i.consume_key(egui::Modifiers::NONE, Key::Tab)
                                    || (!i.modifiers.shift
                                        && i.consume_key(egui::Modifiers::NONE, Key::Enter))
                                {
                                    accept_popup_idx = Some(self.popup_selected_idx);
                                }
                            });
                        } else {
                            enter_without_shift = ui.input_mut(|i| {
                                !i.modifiers.shift && i.consume_key(egui::Modifiers::NONE, Key::Enter)
                            });
                        }

                        // Input row: multi-line box + Zalo Blue Send button
                        let mut trigger_send = false;
                        let mut composer_box_rect = Rect::NOTHING;
                        ui.horizontal(|ui| {
                            let input_width = (ui.available_width() - 82.0).max(160.0);

                            let frame_out = Frame::new()
                                .fill(p.input_bg)
                                .stroke(Stroke::new(1.0_f32, p.border))
                                .corner_radius(CornerRadius::same(10))
                                .inner_margin(Margin::symmetric(10, 7))
                                .show(ui, |ui| {
                                    TextEdit::multiline(&mut self.composer)
                                        .id(Id::new("chat_composer_input"))
                                        .frame(false)
                                        .desired_rows(1)
                                        .desired_width(input_width - 20.0)
                                        .hint_text(format!("Nhập tin nhắn tới {thread_title}..."))
                                        .show(ui)
                                });
                            composer_box_rect = frame_out.response.rect;
                            let mut edit_out = frame_out.inner;
                            let edit_resp = edit_out.response;

                            if let Some(target_char) = self.composer_set_cursor.take() {
                                edit_out.state.cursor.set_char_range(Some(
                                    egui::text::CCursorRange::one(egui::text::CCursor::new(
                                        target_char,
                                    )),
                                ));
                                edit_out.state.store(ctx, edit_resp.id);
                                self.composer_cursor_char = target_char;
                                ctx.memory_mut(|m| m.request_focus(edit_resp.id));
                            } else if let Some(cr) = edit_out.state.cursor.char_range() {
                                self.composer_cursor_char = cr.primary.index;
                            } else {
                                self.composer_cursor_char = self.composer.chars().count();
                            }

                            if edit_resp.changed() {
                                self.dismissed_trigger_pos = None;
                                self.popup_selected_idx = 0;
                                // Prune mentions whose @Display text was manually deleted from composer
                                self.composer_mentions
                                    .retain(|m| self.composer.contains(&m.display));
                                // Outbound Typing Indicator: notify peer when user types (throttled 3.5s)
                                if !self.composer.trim().is_empty() {
                                    let should_emit = match &self.last_typing_sent {
                                        Some((last_tid, ts)) => {
                                            last_tid != &tid
                                                || ts.elapsed() >= Duration::from_millis(3500)
                                        }
                                        None => true,
                                    };
                                    if should_emit {
                                        self.last_typing_sent = Some((tid.clone(), Instant::now()));
                                        let _ = self.worker.cmd_tx.send(UiCommand::SendTyping {
                                            thread_id: tid.clone(),
                                            is_group,
                                        });
                                    }
                                }
                            }

                            if enter_without_shift
                                && (edit_resp.has_focus() || !self.pending_attachments.is_empty())
                            {
                                trigger_send = true;
                            }

                            let can_send = !self.composer.trim().is_empty()
                                || !self.pending_attachments.is_empty();
                            let send_lbl = if self.pending_edit.is_some() {
                                "Lưu sửa"
                            } else {
                                "Gửi"
                            };
                            let send_btn = Button::new(
                                RichText::new(send_lbl)
                                    .size(14.0)
                                    .strong()
                                    .color(Color32::WHITE),
                            )
                            .fill(if can_send {
                                if self.pending_edit.is_some() {
                                    p.warn_amber
                                } else {
                                    p.accent
                                }
                            } else {
                                p.text_muted
                            })
                            .corner_radius(CornerRadius::same(10))
                            .min_size(Vec2::new(72.0, 34.0));

                            if ui.add_enabled(can_send, send_btn).clicked() {
                                trigger_send = true;
                            }
                        });

                        // Floating `@` Mention or `/` Quick Reply popup anchored cleanly above composer
                        let mut open_quick_reply_settings = false;
                        if popup_active && composer_box_rect.is_positive() {
                            let popup_width = composer_box_rect.width().clamp(280.0, 460.0);
                            let anchor = Pos2::new(
                                composer_box_rect.min.x,
                                (composer_box_rect.min.y - 8.0).max(60.0),
                            );
                            egui::Area::new(Id::new("composer_autocomplete_popup"))
                                .order(egui::Order::Foreground)
                                .pivot(Align2::LEFT_BOTTOM)
                                .fixed_pos(anchor)
                                .show(ctx, |ui| {
                                    Frame::new()
                                        .fill(p.surface_bg)
                                        .stroke(Stroke::new(1.0_f32, p.border))
                                        .corner_radius(CornerRadius::same(12))
                                        .shadow(egui::epaint::Shadow {
                                            offset: [0, 4],
                                            blur: 14,
                                            spread: 0,
                                            color: Color32::from_black_alpha(45),
                                        })
                                        .inner_margin(Margin::symmetric(8, 7))
                                        .show(ui, |ui| {
                                            ui.set_width(popup_width);
                                            if let Some((_, _, ref query, ref items)) = slash_match {
                                                ui.horizontal(|ui| {
                                                    ui.label(
                                                        RichText::new(if query.is_empty() {
                                                            "⚡ Tin nhắn mẫu nhanh (↑↓ chọn • Enter/Tab chèn)"
                                                                .to_string()
                                                        } else {
                                                            format!("⚡ Gõ tắt: /{query}")
                                                        })
                                                        .small()
                                                        .strong()
                                                        .color(p.text_muted),
                                                    );
                                                    ui.with_layout(
                                                        Layout::right_to_left(Align::Center),
                                                        |ui| {
                                                            if ui
                                                                .small_button("⚙ Quản lý")
                                                                .clicked()
                                                            {
                                                                open_quick_reply_settings = true;
                                                            }
                                                        },
                                                    );
                                                });
                                                ui.add_space(4.0);
                                                egui::ScrollArea::vertical()
                                                    .id_salt("slash_popup_scroll")
                                                    .max_height(220.0)
                                                    .show(ui, |ui| {
                                                        for (idx, qr) in items.iter().enumerate() {
                                                            let is_sel =
                                                                idx == self.popup_selected_idx;
                                                            let row_fill = if is_sel {
                                                                p.sidebar_selected
                                                            } else {
                                                                Color32::TRANSPARENT
                                                            };
                                                            let fr = Frame::new()
                                                                .fill(row_fill)
                                                                .corner_radius(CornerRadius::same(8))
                                                                .inner_margin(Margin::symmetric(8, 5))
                                                                .show(ui, |ui| {
                                                                    ui.set_width(
                                                                        (popup_width - 20.0)
                                                                            .max(180.0),
                                                                    );
                                                                    ui.horizontal(|ui| {
                                                                        Frame::new()
                                                                            .fill(p.accent)
                                                                            .corner_radius(
                                                                                CornerRadius::same(6),
                                                                            )
                                                                            .inner_margin(
                                                                                Margin::symmetric(
                                                                                    6, 1,
                                                                                ),
                                                                            )
                                                                            .show(ui, |ui| {
                                                                                ui.label(
                                                                                    RichText::new(
                                                                                        format!(
                                                                                            "/{}",
                                                                                            qr.shortcut
                                                                                        ),
                                                                                    )
                                                                                    .small()
                                                                                    .strong()
                                                                                    .color(
                                                                                        Color32::WHITE,
                                                                                    ),
                                                                                );
                                                                            });
                                                                        if !qr.title.trim().is_empty()
                                                                        {
                                                                            ui.label(
                                                                                RichText::new(
                                                                                    &qr.title,
                                                                                )
                                                                                .strong()
                                                                                .size(12.5)
                                                                                .color(
                                                                                    p.text_primary,
                                                                                ),
                                                                            );
                                                                        }
                                                                    });
                                                                    let one_line: String = qr
                                                                        .content
                                                                        .chars()
                                                                        .map(|c| {
                                                                            if c == '\n'
                                                                                || c == '\r'
                                                                            {
                                                                                ' '
                                                                            } else {
                                                                                c
                                                                            }
                                                                        })
                                                                        .take(72)
                                                                        .collect();
                                                                    ui.label(
                                                                        RichText::new(one_line)
                                                                            .small()
                                                                            .color(p.text_muted),
                                                                    );
                                                                });
                                                            let resp = ui
                                                                .interact(
                                                                    fr.response.rect,
                                                                    Id::new(("slash_item", idx)),
                                                                    Sense::click(),
                                                                )
                                                                .on_hover_cursor(
                                                                    CursorIcon::PointingHand,
                                                                );
                                                            if is_sel && popup_nav_moved {
                                                                resp.scroll_to_me(Some(
                                                                    Align::Center,
                                                                ));
                                                            }
                                                            if resp.hovered() {
                                                                self.popup_selected_idx = idx;
                                                            }
                                                            if resp.clicked() {
                                                                accept_popup_idx = Some(idx);
                                                            }
                                                        }
                                                    });
                                            } else if let Some((_, _, ref query, ref items)) =
                                                mention_match
                                            {
                                                ui.label(
                                                    RichText::new(if query.is_empty() {
                                                        "👥 Nhắc tên thành viên (↑↓ chọn • Enter/Tab chèn)"
                                                            .to_string()
                                                    } else {
                                                        format!("👥 Tìm thành viên: @{query}")
                                                    })
                                                    .small()
                                                    .strong()
                                                    .color(p.text_muted),
                                                );
                                                ui.add_space(4.0);
                                                egui::ScrollArea::vertical()
                                                    .id_salt("mention_popup_scroll")
                                                    .max_height(220.0)
                                                    .show(ui, |ui| {
                                                        for (idx, (uid, name, avt_url, is_all)) in
                                                            items.iter().enumerate()
                                                        {
                                                            let is_sel =
                                                                idx == self.popup_selected_idx;
                                                            let row_fill = if is_sel {
                                                                p.sidebar_selected
                                                            } else {
                                                                Color32::TRANSPARENT
                                                            };
                                                            if let Some(url) = avt_url {
                                                                if !url.is_empty()
                                                                    && self
                                                                        .avatars
                                                                        .peek(uid)
                                                                        .is_none()
                                                                    && self
                                                                        .avatars
                                                                        .mark_requested(uid)
                                                                {
                                                                    let _ =
                                                                        self.worker.cmd_tx.send(
                                                                            UiCommand::RequestAvatar {
                                                                                id: uid.clone(),
                                                                                url: url.clone(),
                                                                            },
                                                                        );
                                                                }
                                                            }
                                                            let fr = Frame::new()
                                                                .fill(row_fill)
                                                                .corner_radius(CornerRadius::same(8))
                                                                .inner_margin(Margin::symmetric(8, 5))
                                                                .show(ui, |ui| {
                                                                    ui.set_width(
                                                                        (popup_width - 20.0)
                                                                            .max(180.0),
                                                                    );
                                                                    ui.horizontal(|ui| {
                                                                        let (av_rect, _) = ui
                                                                            .allocate_exact_size(
                                                                                Vec2::splat(26.0),
                                                                                Sense::hover(),
                                                                            );
                                                                        if *is_all {
                                                                            ui.painter()
                                                                                .circle_filled(
                                                                                    av_rect
                                                                                        .center(),
                                                                                    13.0,
                                                                                    p.accent,
                                                                                );
                                                                            ui.painter().text(
                                                                                av_rect.center(),
                                                                                Align2::CENTER_CENTER,
                                                                                "@",
                                                                                egui::FontId::proportional(13.0),
                                                                                Color32::WHITE,
                                                                            );
                                                                        } else if let Some(tex) =
                                                                            self.avatars.peek(uid)
                                                                        {
                                                                            ui.painter().image(
                                                                                tex.id(),
                                                                                av_rect,
                                                                                Rect::from_min_max(
                                                                                    Pos2::ZERO,
                                                                                    Pos2::new(
                                                                                        1.0, 1.0,
                                                                                    ),
                                                                                ),
                                                                                Color32::WHITE,
                                                                            );
                                                                        } else {
                                                                            ui.painter()
                                                                                .circle_filled(
                                                                                    av_rect
                                                                                        .center(),
                                                                                    13.0,
                                                                                    theme::avatar_color_for(
                                                                                        uid,
                                                                                    ),
                                                                                );
                                                                            ui.painter().text(
                                                                                av_rect.center(),
                                                                                Align2::CENTER_CENTER,
                                                                                theme::initials_for(
                                                                                    name,
                                                                                ),
                                                                                egui::FontId::proportional(11.0),
                                                                                Color32::WHITE,
                                                                            );
                                                                        }
                                                                        ui.vertical(|ui| {
                                                                            ui.spacing_mut()
                                                                                .item_spacing
                                                                                .y = 1.0;
                                                                            let title = if *is_all {
                                                                                "@All".to_string()
                                                                            } else {
                                                                                name.clone()
                                                                            };
                                                                            ui.label(
                                                                                RichText::new(title)
                                                                                    .strong()
                                                                                    .size(13.0)
                                                                                    .color(
                                                                                        p.text_primary,
                                                                                    ),
                                                                            );
                                                                            if *is_all {
                                                                                ui.label(
                                                                                    RichText::new(
                                                                                        "Nhắc toàn bộ thành viên trong nhóm",
                                                                                    )
                                                                                    .small()
                                                                                    .color(
                                                                                        p.text_muted,
                                                                                    ),
                                                                                );
                                                                            }
                                                                        });
                                                                    });
                                                                });
                                                            let resp = ui
                                                                .interact(
                                                                    fr.response.rect,
                                                                    Id::new(("mention_item", idx)),
                                                                    Sense::click(),
                                                                )
                                                                .on_hover_cursor(
                                                                    CursorIcon::PointingHand,
                                                                );
                                                            if is_sel && popup_nav_moved {
                                                                resp.scroll_to_me(Some(
                                                                    Align::Center,
                                                                ));
                                                            }
                                                            if resp.hovered() {
                                                                self.popup_selected_idx = idx;
                                                            }
                                                            if resp.clicked() {
                                                                accept_popup_idx = Some(idx);
                                                            }
                                                        }
                                                    });
                                            }
                                        });
                                });
                        }

                        if open_quick_reply_settings {
                            self.settings_tab = SettingsTab::Appearance;
                            self.tab = ActiveTab::VaultSettings;
                        }

                        // Apply accepted `/` Quick Reply or `@` Mention into composer
                        if let Some(idx) = accept_popup_idx {
                            if let Some((start_char, end_char, _, ref items)) = slash_match {
                                if let Some(qr) = items.get(idx) {
                                    let (new_text, new_cursor) = replace_char_range(
                                        &self.composer,
                                        start_char,
                                        end_char,
                                        &qr.content,
                                    );
                                    self.composer = new_text;
                                    self.composer_set_cursor = Some(new_cursor);
                                    self.popup_selected_idx = 0;
                                    self.dismissed_trigger_pos = None;
                                    ctx.request_repaint();
                                }
                            } else if let Some((start_char, end_char, _, ref items)) = mention_match
                            {
                                if let Some((uid, name, _, _)) = items.get(idx) {
                                    let display = format!("@{name}");
                                    let end_b = char_idx_to_byte(&self.composer, end_char);
                                    let has_trailing_space = self.composer[end_b..].starts_with(' ');
                                    let insert = if has_trailing_space {
                                        display.clone()
                                    } else {
                                        format!("{display} ")
                                    };
                                    let (new_text, mut new_cursor) = replace_char_range(
                                        &self.composer,
                                        start_char,
                                        end_char,
                                        &insert,
                                    );
                                    if has_trailing_space {
                                        new_cursor += 1;
                                    }
                                    self.composer = new_text;
                                    self.composer_mentions.push(ComposerMention {
                                        uid: uid.clone(),
                                        display,
                                    });
                                    self.composer_set_cursor = Some(new_cursor);
                                    self.popup_selected_idx = 0;
                                    self.dismissed_trigger_pos = None;
                                    ctx.request_repaint();
                                }
                            }
                        }

                        if trigger_send
                            && (!self.composer.trim().is_empty()
                                || !self.pending_attachments.is_empty())
                        {
                            // 1) Dispatch all staged images & files first (Zalo PC behavior)
                            let staged = std::mem::take(&mut self.pending_attachments);
                            for att in staged {
                                match att {
                                    PendingAttachment::Image {
                                        bytes,
                                        filename,
                                        width,
                                        height,
                                        ..
                                    } => {
                                        let _ = self.worker.cmd_tx.send(UiCommand::SendImage {
                                            thread_id: tid.clone(),
                                            is_group,
                                            bytes,
                                            filename,
                                            width,
                                            height,
                                        });
                                    }
                                    PendingAttachment::File { path, .. } => {
                                        let _ = self.worker.cmd_tx.send(UiCommand::SendFile {
                                            thread_id: tid.clone(),
                                            is_group,
                                            path,
                                        });
                                    }
                                }
                            }

                            // 2) Dispatch typed text / caption message if non-empty
                            let text = std::mem::take(&mut self.composer).trim().to_string();
                            let selected_mentions = std::mem::take(&mut self.composer_mentions);
                            let outgoing_mentions =
                                build_outgoing_mentions(&text, &selected_mentions, is_group);
                            self.composer_cursor_char = 0;
                            self.dismissed_trigger_pos = None;
                            self.popup_selected_idx = 0;
                            self.drafts.remove(&tid);
                            if !text.is_empty() {
                                if let Some(orig) = self.pending_edit.take() {
                                    let _ = self.worker.cmd_tx.send(UiCommand::EditMessage {
                                        thread_id: tid.clone(),
                                        is_group,
                                        old_msg_id: orig.msg_id,
                                        old_cli_msg_id: orig.cli_msg_id,
                                        new_text: text,
                                    });
                                } else {
                                    let now = chrono::Utc::now().timestamp_millis();
                                    let local_id = format!("local_{now}");
                                    let display_text = if let Some(ref q) = self.pending_reply {
                                        let short_q: String = q.text.chars().take(80).collect();
                                        format!("↪ {}: \"{short_q}\"\n{text}", q.sender_name)
                                    } else {
                                        text.clone()
                                    };
                                    self.pending_outbound.push(PendingOutbound {
                                        local_id: local_id.clone(),
                                        thread_id: tid.clone(),
                                        content: display_text,
                                        failed: false,
                                    });
                                    if let Some(quote) = self.pending_reply.take() {
                                        let _ =
                                            self.worker.cmd_tx.send(UiCommand::SendReplyMessage {
                                                local_id,
                                                thread_id: tid.clone(),
                                                is_group,
                                                text,
                                                quote,
                                                mentions: outgoing_mentions,
                                            });
                                    } else {
                                        let _ = self.worker.cmd_tx.send(UiCommand::SendMessage {
                                            local_id,
                                            thread_id: tid.clone(),
                                            is_group,
                                            text,
                                            mentions: outgoing_mentions,
                                        });
                                    }
                                }
                            }
                            self.show_emoji_picker = false;
                            self.force_scroll_bottom = true;
                            self.near_bottom = true;
                        }
                    });

                // Paint custom blurred wallpaper behind the scrollable message canvas (pinned)
                if self.config.desktop.wallpaper_on_chat {
                    if let Some(ref tex) = self.wallpaper_tex {
                        wallpaper::paint_wallpaper(
                            ui.painter(),
                            ui.available_rect_before_wrap(),
                            tex,
                            self.wallpaper_ambient_tex.as_ref(),
                            &p,
                            self.config.desktop.wallpaper_fit,
                            self.config.desktop.wallpaper_position,
                            self.config.desktop.wallpaper_opacity,
                        );
                    }
                }

                // Scrollable Chat Bubble Feed (Smart non-jumping scroll!)
                let mut actions = BubbleActions::default();
                let mut chat_avatar_reqs: Vec<(String, String)> = Vec::new();
                let should_stick = self.force_scroll_bottom || self.near_bottom;

                let scroll_out = egui::ScrollArea::vertical()
                    .id_salt(("msg_scroll", &tid))
                    .stick_to_bottom(should_stick)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        Frame::new()
                            .inner_margin(Margin::symmetric(18, 14))
                            .show(ui, |ui| {
                                let pending_for_thread: Vec<PendingOutbound> = self
                                    .pending_outbound
                                    .iter()
                                    .filter(|po| po.thread_id == tid)
                                    .cloned()
                                    .collect();

                                if self.messages.is_empty() && pending_for_thread.is_empty() {
                                    let is_cloud_loading = self.cloud_loading_threads.contains(&tid);
                                    let load_timed_out = self.loading_thread
                                        && self
                                            .loading_thread_since
                                            .map(|t| t.elapsed() >= Duration::from_secs(6))
                                            .unwrap_or(false);
                                    ui.add_space(48.0);
                                    ui.vertical_centered(|ui| {
                                        if self.loading_thread && !load_timed_out {
                                            Frame::new()
                                                .fill(p.surface_bg)
                                                .stroke(Stroke::new(1.0_f32, p.border))
                                                .corner_radius(CornerRadius::same(12))
                                                .inner_margin(Margin::symmetric(20, 14))
                                                .show(ui, |ui| {
                                                    ui.label(
                                                        RichText::new("⏳ Đang mở cuộc trò chuyện từ bộ nhớ cục bộ...")
                                                            .color(p.text_secondary),
                                                    );
                                                    ui.add_space(8.0);
                                                    // Static lightweight skeleton bars (0% CPU)
                                                    for w in [210.0_f32, 160.0_f32] {
                                                        let (r, _) = ui.allocate_exact_size(
                                                            Vec2::new(w, 10.0),
                                                            Sense::hover(),
                                                        );
                                                        ui.painter().rect_filled(
                                                            r,
                                                            CornerRadius::same(5),
                                                            p.input_bg,
                                                        );
                                                        ui.add_space(5.0);
                                                    }
                                                });
                                        } else if load_timed_out {
                                            ui.label(
                                                RichText::new("⚠ Phản hồi chậm hơn bình thường khi nạp cuộc trò chuyện.")
                                                    .color(p.warn_amber),
                                            );
                                            ui.add_space(8.0);
                                            if ui
                                                .add(
                                                    Button::new(
                                                        RichText::new("↻ Thử tải lại")
                                                            .color(Color32::WHITE)
                                                            .strong(),
                                                    )
                                                    .fill(p.accent)
                                                    .corner_radius(CornerRadius::same(8)),
                                                )
                                                .clicked()
                                            {
                                                self.loading_thread = true;
                                                self.loading_thread_since = Some(Instant::now());
                                                let _ = self
                                                    .worker
                                                    .cmd_tx
                                                    .send(UiCommand::SelectThread(tid.clone()));
                                                let _ = self.worker.cmd_tx.send(
                                                    UiCommand::LoadOlderHistory {
                                                        thread_id: tid.clone(),
                                                        is_group,
                                                        current_limit: self.messages_limit,
                                                    },
                                                );
                                            }
                                        } else if is_cloud_loading {
                                            Frame::new()
                                                .fill(p.surface_bg)
                                                .stroke(Stroke::new(1.0_f32, p.accent.gamma_multiply(0.4)))
                                                .corner_radius(CornerRadius::same(12))
                                                .inner_margin(Margin::symmetric(20, 14))
                                                .show(ui, |ui| {
                                                    ui.label(
                                                        RichText::new("☁ Đang tải nhanh tin nhắn gần nhất từ Zalo Cloud...")
                                                            .color(p.text_primary),
                                                    );
                                                    ui.add_space(4.0);
                                                    ui.label(
                                                        RichText::new("Bạn vẫn có thể chuyển sang cuộc trò chuyện khác bình thường.")
                                                            .small()
                                                            .color(p.text_muted),
                                                    );
                                                });
                                        } else {
                                            ui.label(
                                                RichText::new("Chưa có tin nhắn nào được lưu cục bộ.")
                                                    .color(p.text_secondary),
                                            );
                                            ui.add_space(6.0);
                                            ui.horizontal(|ui| {
                                                ui.add_space(12.0);
                                                if ui
                                                    .add(
                                                        Button::new(
                                                            RichText::new("☁ Tải tin từ Zalo Cloud")
                                                                .color(Color32::WHITE),
                                                        )
                                                        .fill(p.accent)
                                                        .corner_radius(CornerRadius::same(8)),
                                                    )
                                                    .clicked()
                                                {
                                                    let _ = self.worker.cmd_tx.send(
                                                        UiCommand::LoadOlderHistory {
                                                            thread_id: tid.clone(),
                                                            is_group,
                                                            current_limit: self.messages_limit,
                                                        },
                                                    );
                                                }
                                            });
                                        }
                                    });
                                    return;
                                }

                                let avail_w = ui.available_width();
                                let max_bubble_w = (avail_w * 0.66).clamp(220.0, 540.0);
                                let feed_rect = ui.max_rect();
                                let mut prev_day_key: Option<(i32, u32, u32)> = None;
                                let msgs_snapshot: Vec<MessageRecord> = self
                                    .messages
                                    .iter()
                                    .filter(|m| m.thread_id == tid)
                                    .cloned()
                                    .collect();

                                // Group consecutive burst photos from the same sender (<= 2 min apart)
                                // into sleek Zalo-style Photo Album grids!
                                let display_groups = group_messages_with_albums(&msgs_snapshot);
                                let group_metas: Vec<DisplayGroupMeta<'_>> = display_groups
                                    .iter()
                                    .map(|g| display_group_meta(g, &msgs_snapshot))
                                    .collect();

                                for (g_idx, group) in display_groups.iter().enumerate() {
                                    let meta = &group_metas[g_idx];
                                    let prev_meta = g_idx.checked_sub(1).map(|i| &group_metas[i]);
                                    let next_meta = group_metas.get(g_idx + 1);
                                    let same_cluster_as_prev =
                                        prev_meta.is_some_and(|pm| are_same_bubble_cluster(pm, meta));
                                    let same_cluster_as_next =
                                        next_meta.is_some_and(|nm| are_same_bubble_cluster(meta, nm));

                                    match group {
                                        ChatDisplayGroup::Album(indices) => {
                                            let first = &msgs_snapshot[indices[0]];
                                            let last = &msgs_snapshot[*indices.last().unwrap_or(&indices[0])];
                                            if let Some(dk) = meta.day_key {
                                                if prev_day_key != Some(dk) {
                                                    prev_day_key = Some(dk);
                                                    draw_date_divider(
                                                        ui,
                                                        &format_date_divider(first.ts_ms),
                                                        &p,
                                                    );
                                                }
                                            }

                                            let time_str = Local
                                                .timestamp_millis_opt(last.ts_ms)
                                                .single()
                                                .map(|dt| dt.format("%H:%M").to_string())
                                                .unwrap_or_default();
                                            let send_badge = if last.is_self
                                                && (self.acked_sent_ids.contains(&last.msg_id)
                                                    || last.msg_id.starts_with("local_"))
                                            {
                                                " ✓"
                                            } else {
                                                ""
                                            };
                                            let album_msgs: Vec<&MessageRecord> = indices
                                                .iter()
                                                .map(|&i| &msgs_snapshot[i])
                                                .collect();
                                            let footer_ts = format!(
                                                "📷 {} ảnh  •  {time_str}{send_badge}",
                                                album_msgs.len()
                                            );

                                            let album_w = album_grid_exact_width(album_msgs.len());
                                            let corners = bubble_corner_radius(
                                                first.is_self,
                                                same_cluster_as_prev,
                                                same_cluster_as_next,
                                            );
                                            ui.add_space(if same_cluster_as_prev { 3.0 } else { 10.0 });
                                            if first.is_self {
                                                ui.with_layout(
                                                    Layout::right_to_left(Align::TOP),
                                                    |ui| {
                                                        ui.add_space(8.0);
                                                        modern_bubble_frame(
                                                            &p,
                                                            true,
                                                            false,
                                                            false,
                                                            corners,
                                                            Margin::same(7),
                                                        )
                                                        .show(ui, |ui| {
                                                            ui.set_width(album_w);
                                                            ui.set_max_width(album_w);
                                                            ui.with_layout(
                                                                Layout::top_down(Align::LEFT),
                                                                |ui| {
                                                                    self.render_photo_album_body(
                                                                        ui,
                                                                        &album_msgs,
                                                                        &footer_ts,
                                                                        &mut actions,
                                                                    );
                                                                },
                                                            );
                                                        });
                                                    },
                                                );
                                            } else {
                                                ui.horizontal_top(|ui| {
                                                    let (ava_box, _) = ui.allocate_exact_size(
                                                        Vec2::new(32.0, 32.0),
                                                        Sense::hover(),
                                                    );
                                                    if !same_cluster_as_prev {
                                                        theme::draw_avatar(
                                                            ui,
                                                            ava_box.center(),
                                                            15.0,
                                                            &first.sender_id,
                                                            &first.sender_name,
                                                            false,
                                                            self.avatars.peek(&first.sender_id),
                                                            p.chat_bg,
                                                        );
                                                    }
                                                    ui.add_space(4.0);
                                                    ui.vertical(|ui| {
                                                        if is_group && !same_cluster_as_prev {
                                                            ui.label(
                                                                RichText::new(&first.sender_name)
                                                                    .small()
                                                                    .strong()
                                                                    .color(theme::avatar_color_for(
                                                                        &first.sender_id,
                                                                    )),
                                                            );
                                                            ui.add_space(2.0);
                                                        }
                                                        modern_bubble_frame(
                                                            &p,
                                                            false,
                                                            false,
                                                            false,
                                                            corners,
                                                            Margin::same(7),
                                                        )
                                                        .show(ui, |ui| {
                                                            ui.set_width(album_w);
                                                            ui.set_max_width(album_w);
                                                            ui.with_layout(
                                                                Layout::top_down(Align::LEFT),
                                                                |ui| {
                                                                    self.render_photo_album_body(
                                                                        ui,
                                                                        &album_msgs,
                                                                        &footer_ts,
                                                                        &mut actions,
                                                                    );
                                                                },
                                                            );
                                                        });
                                                    });
                                                });
                                            }
                                        }
                                        ChatDisplayGroup::Single(idx) => {
                                            let msg = &msgs_snapshot[*idx];
                                            if let Some(dk) = meta.day_key {
                                                if prev_day_key != Some(dk) {
                                                    prev_day_key = Some(dk);
                                                    draw_date_divider(
                                                        ui,
                                                        &format_date_divider(msg.ts_ms),
                                                        &p,
                                                    );
                                                }
                                            }

                                            let time_str = Local
                                                .timestamp_millis_opt(msg.ts_ms)
                                                .single()
                                                .map(|dt| dt.format("%H:%M").to_string())
                                                .unwrap_or_default();

                                            let is_photo = is_photo_msg(msg);
                                            let is_file = is_file_msg(msg);
                                            let send_badge = if msg.is_self
                                                && (self.acked_sent_ids.contains(&msg.msg_id)
                                                    || msg.msg_id.starts_with("local_"))
                                            {
                                                " ✓"
                                            } else {
                                                ""
                                            };
                                            let star_prefix =
                                                if self.starred_ids.contains(&msg.msg_id) {
                                                    "⭐ "
                                                } else {
                                                    ""
                                                };
                                            let full_ts =
                                                format!("{star_prefix}{time_str}{send_badge}");

                                            let is_search_hit = self.in_chat_search_open
                                                && self.scroll_to_msg_id.as_deref()
                                                    == Some(msg.msg_id.as_str());
                                            let gap_y = if self.config.desktop.compact_mode {
                                                if same_cluster_as_prev { 2.0 } else { 6.0 }
                                            } else if same_cluster_as_prev {
                                                3.0
                                            } else {
                                                10.0
                                            };
                                            ui.add_space(gap_y);

                                            let pointer_pos = ui.input(|i| i.pointer.hover_pos());
                                            let is_row_hovered = self.hovered_msg_id.as_deref()
                                                == Some(msg.msg_id.as_str());
                                            let corners = bubble_corner_radius(
                                                msg.is_self,
                                                same_cluster_as_prev,
                                                same_cluster_as_next,
                                            );
                                            let reactions: Vec<ReactionSummary> = msg
                                                .reactions_json
                                                .as_deref()
                                                .map(parse_reactions_json)
                                                .unwrap_or_default();

                                            let layout_plan = self.measure_bubble_layout(
                                                ui,
                                                msg,
                                                is_photo,
                                                is_file,
                                                &full_ts,
                                                max_bubble_w,
                                            );
                                            let bubble_margin = if is_photo
                                                && msg.content.trim().is_empty()
                                            {
                                                Margin::same(6)
                                            } else {
                                                Margin::symmetric(13, 8)
                                            };

                                            if msg.is_self {
                                                let mut bubble_rect = Rect::NOTHING;
                                                let row_resp = ui.with_layout(
                                                    Layout::right_to_left(Align::TOP),
                                                    |ui| {
                                                        ui.add_space(8.0);
                                                        let b_resp = modern_bubble_frame(
                                                            &p,
                                                            true,
                                                            is_row_hovered,
                                                            is_search_hit,
                                                            corners,
                                                            bubble_margin,
                                                        )
                                                        .show(ui, |ui| {
                                                            ui.set_width(layout_plan.inner_w);
                                                            ui.set_max_width(layout_plan.inner_w);
                                                            ui.with_layout(
                                                                Layout::top_down(Align::LEFT),
                                                                |ui| {
                                                                    self.render_bubble_body(
                                                                        ui,
                                                                        msg,
                                                                        is_photo,
                                                                        is_file,
                                                                        &full_ts,
                                                                        p.bubble_self_text,
                                                                        layout_plan,
                                                                        &mut actions,
                                                                    );
                                                                },
                                                            );
                                                        });
                                                        bubble_rect = b_resp.response.rect;
                                                        if is_search_hit {
                                                            b_resp.response.scroll_to_me(Some(Align::Center));
                                                        }
                                                        if let Some(ptr) = ui.input(|i| {
                                                            if i.pointer.secondary_clicked() {
                                                                i.pointer.interact_pos()
                                                            } else {
                                                                None
                                                            }
                                                        }) {
                                                            if bubble_rect.contains(ptr) {
                                                                actions.open_menu =
                                                                    Some((msg.clone(), ptr));
                                                            }
                                                        }
                                                        let strip_rect = if is_row_hovered {
                                                            Some(self.render_bubble_action_strip(
                                                                ui,
                                                                msg,
                                                                &mut actions,
                                                            ))
                                                        } else {
                                                            None
                                                        };
                                                        match strip_rect {
                                                            Some(sr) => bubble_rect.union(sr).expand(4.0),
                                                            None => bubble_rect.expand2(Vec2::new(8.0, 2.0)),
                                                        }
                                                    },
                                                );
                                                let mut hit_rect = row_resp.inner;
                                                if !reactions.is_empty() {
                                                    if let Some(pr) = self
                                                        .render_floating_reaction_pills(
                                                            ui,
                                                            msg,
                                                            &reactions,
                                                            bubble_rect,
                                                            feed_rect,
                                                            max_bubble_w,
                                                            &mut actions,
                                                        )
                                                    {
                                                        hit_rect = hit_rect.union(pr).expand(3.0);
                                                    }
                                                    ui.add_space(15.0);
                                                }
                                                if pointer_pos.is_some_and(|pt| hit_rect.contains(pt)) {
                                                    self.hovered_msg_id = Some(msg.msg_id.clone());
                                                } else if is_row_hovered {
                                                    self.hovered_msg_id = None;
                                                }
                                            } else {
                                                let mut hit_rect = Rect::NOTHING;
                                                let mut bubble_rect = Rect::NOTHING;
                                                ui.horizontal_top(|ui| {
                                                    let (ava_box, _) = ui.allocate_exact_size(
                                                        Vec2::new(32.0, 32.0),
                                                        Sense::hover(),
                                                    );
                                                    if !same_cluster_as_prev {
                                                        if ui.is_rect_visible(ava_box)
                                                            && self.avatars.peek(&msg.sender_id).is_none()
                                                        {
                                                            if let Some(url) =
                                                                self.avatar_urls.get(&msg.sender_id)
                                                            {
                                                                chat_avatar_reqs.push((
                                                                    msg.sender_id.clone(),
                                                                    url.clone(),
                                                                ));
                                                            }
                                                        }
                                                        theme::draw_avatar(
                                                            ui,
                                                            ava_box.center(),
                                                            15.0,
                                                            &msg.sender_id,
                                                            &msg.sender_name,
                                                            false,
                                                            self.avatars.peek(&msg.sender_id),
                                                            p.chat_bg,
                                                        );
                                                    }
                                                    ui.add_space(4.0);
                                                    ui.vertical(|ui| {
                                                        if is_group && !same_cluster_as_prev {
                                                            ui.label(
                                                                RichText::new(&msg.sender_name)
                                                                    .small()
                                                                    .strong()
                                                                    .color(theme::avatar_color_for(
                                                                        &msg.sender_id,
                                                                    )),
                                                            );
                                                            ui.add_space(2.0);
                                                        }
                                                        ui.horizontal_top(|ui| {
                                                            let b_resp = modern_bubble_frame(
                                                                &p,
                                                                false,
                                                                is_row_hovered,
                                                                is_search_hit,
                                                                corners,
                                                                bubble_margin,
                                                            )
                                                            .show(ui, |ui| {
                                                                ui.set_width(layout_plan.inner_w);
                                                                ui.set_max_width(layout_plan.inner_w);
                                                                ui.with_layout(
                                                                    Layout::top_down(Align::LEFT),
                                                                    |ui| {
                                                                        self.render_bubble_body(
                                                                            ui,
                                                                            msg,
                                                                            is_photo,
                                                                            is_file,
                                                                            &full_ts,
                                                                            p.bubble_other_text,
                                                                            layout_plan,
                                                                            &mut actions,
                                                                        );
                                                                    },
                                                                );
                                                            });
                                                            bubble_rect = b_resp.response.rect;
                                                            if is_search_hit {
                                                                b_resp.response.scroll_to_me(Some(Align::Center));
                                                            }
                                                            if let Some(ptr) = ui.input(|i| {
                                                                if i.pointer.secondary_clicked() {
                                                                    i.pointer.interact_pos()
                                                                } else {
                                                                    None
                                                                }
                                                            }) {
                                                                if bubble_rect.contains(ptr) {
                                                                    actions.open_menu =
                                                                        Some((msg.clone(), ptr));
                                                                }
                                                            }
                                                            let strip_rect = if is_row_hovered {
                                                                Some(self.render_bubble_action_strip(
                                                                    ui,
                                                                    msg,
                                                                    &mut actions,
                                                                ))
                                                            } else {
                                                                None
                                                            };
                                                            hit_rect = match strip_rect {
                                                                Some(sr) => bubble_rect.union(sr).expand(4.0),
                                                                None => bubble_rect.expand2(Vec2::new(8.0, 2.0)),
                                                            };
                                                        });
                                                    });
                                                });
                                                if !reactions.is_empty() {
                                                    if let Some(pr) = self
                                                        .render_floating_reaction_pills(
                                                            ui,
                                                            msg,
                                                            &reactions,
                                                            bubble_rect,
                                                            feed_rect,
                                                            max_bubble_w,
                                                            &mut actions,
                                                        )
                                                    {
                                                        hit_rect = hit_rect.union(pr).expand(3.0);
                                                    }
                                                    ui.add_space(15.0);
                                                }
                                                if pointer_pos.is_some_and(|pt| hit_rect.contains(pt)) {
                                                    self.hovered_msg_id = Some(msg.msg_id.clone());
                                                } else if is_row_hovered {
                                                    self.hovered_msg_id = None;
                                                }
                                            }
                                        }
                                    }
                                }

                                // Optimistic outbound messages currently in flight ("Đang gửi...")
                                for po in &pending_for_thread {
                                    ui.add_space(4.0);
                                    let status_txt = if po.failed {
                                        "✕ Gửi lỗi"
                                    } else {
                                        "⏳ Đang gửi…"
                                    };
                                    let pending_w = measure_plain_bubble_width(
                                        ui,
                                        &po.content,
                                        status_txt,
                                        max_bubble_w,
                                    )
                                    .inner_w;
                                    let pending_corners = bubble_corner_radius(true, false, false);
                                    ui.with_layout(Layout::right_to_left(Align::TOP), |ui| {
                                        ui.add_space(8.0);
                                        let mut frame = modern_bubble_frame(
                                            &p,
                                            true,
                                            false,
                                            false,
                                            pending_corners,
                                            Margin::symmetric(13, 8),
                                        );
                                        frame.fill = p.bubble_self_bg.gamma_multiply(0.86);
                                        if po.failed {
                                            frame.stroke = Stroke::new(1.5_f32, p.badge_red);
                                        }
                                        frame.show(ui, |ui| {
                                            ui.set_width(pending_w);
                                            ui.set_max_width(pending_w);
                                            ui.with_layout(
                                                Layout::top_down(Align::LEFT),
                                                |ui| {
                                                    ui.add(
                                                        egui::Label::new(
                                                            RichText::new(&po.content)
                                                                .color(p.bubble_self_text),
                                                        )
                                                        .wrap(),
                                                    );
                                                    ui.add_space(2.0);
                                                    ui.with_layout(
                                                        Layout::right_to_left(Align::Center),
                                                        |ui| {
                                                            ui.label(
                                                                RichText::new(status_txt)
                                                                    .size(10.5)
                                                                    .color(if po.failed {
                                                                        p.badge_red
                                                                    } else {
                                                                        p.text_muted
                                                                    }),
                                                            );
                                                        },
                                                    );
                                                },
                                            );
                                        });
                                    });
                                }
                            });
                    });

                // Update smart scroll position state
                let max_offset =
                    (scroll_out.content_size.y - scroll_out.inner_rect.height()).max(0.0);
                if self.force_scroll_bottom {
                    self.force_scroll_bottom = false;
                    self.near_bottom = true;
                } else {
                    self.near_bottom = (max_offset - scroll_out.state.offset.y) < 48.0;
                }

                // Dispatch collected bubble actions
                for (uid, url) in chat_avatar_reqs {
                    self.request_avatar_if_needed(&uid, Some(&url));
                }
                if let Some((mh, url, title)) = actions.open_lightbox_key {
                    self.open_lightbox_for(mh, url, title);
                }
                if let Some((media_hash, fallback_url, suggested)) = actions.save_file_req {
                    if let Some(dest) = rfd::FileDialog::new()
                        .set_file_name(&suggested)
                        .save_file()
                    {
                        let _ = self.worker.cmd_tx.send(UiCommand::SaveAttachmentToPath {
                            media_hash,
                            fallback_url,
                            dest_path: dest,
                        });
                    }
                }
                if let Some((media_hash, fallback_url, filename)) = actions.open_file_req {
                    let _ = self.worker.cmd_tx.send(UiCommand::OpenAttachment {
                        media_hash,
                        fallback_url,
                        filename,
                    });
                }
                if let Some(q) = actions.reply_quote {
                    self.pending_edit = None;
                    self.pending_reply = Some(q);
                    ctx.memory_mut(|m| m.request_focus(Id::new("chat_composer_input")));
                }
                if let Some((msg, reaction_key)) = actions.send_reaction {
                    let _ = self.worker.cmd_tx.send(UiCommand::SendReaction {
                        thread_id: tid.clone(),
                        is_group,
                        msg_id: msg.msg_id,
                        cli_msg_id: msg.cli_msg_id,
                        reaction_key,
                    });
                }
                if let Some((msg, pos)) = actions.open_menu {
                    self.show_emoji_picker = false;
                    self.msg_menu = Some((msg, tid.clone(), is_group, pos));
                    self.msg_menu_just_opened = true;
                }
                if let Some(pid) = actions.refresh_poll_id {
                    let _ = self.worker.cmd_tx.send(UiCommand::LoadPollDetail(pid));
                }
                if let Some((poll_id, option_ids)) = actions.vote_poll_req {
                    let _ = self
                        .worker
                        .cmd_tx
                        .send(UiCommand::VotePoll { poll_id, option_ids });
                }
            });
    }

    /// Render a Zalo-style multi-photo Album grid (2-col for 2 or 4 photos, 3-col for 3 or 5+ photos)
    /// with zero-distortion center-cropped square tiles, Lightbox click, and right-click menu per photo.
    fn render_photo_album_body(
        &mut self,
        ui: &mut egui::Ui,
        photos: &[&MessageRecord],
        footer_ts: &str,
        actions: &mut BubbleActions,
    ) {
        let p = self.palette;
        let count = photos.len();
        let (cols, tile_sz) = album_grid_layout(count);
        let gap = 4.0_f32;
        let exact_w = album_grid_exact_width(count);
        ui.set_width(exact_w);
        ui.set_max_width(exact_w);
        let mut thumb_reqs: Vec<String> = Vec::new();

        for row_chunk in photos.chunks(cols) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                for msg in row_chunk {
                    let (tile_rect, resp) =
                        ui.allocate_exact_size(Vec2::splat(tile_sz), Sense::click());
                    ui.painter()
                        .rect_filled(tile_rect, CornerRadius::same(8), p.input_bg);

                    let mut painted = false;
                    if let Some(ref th) = msg.thumb_hash {
                        if let Some(tex) = self.textures.get(th) {
                            let uv = center_crop_square_uv(tex.size_vec2());
                            ui.painter()
                                .image(tex.id(), tile_rect, uv, Color32::WHITE);
                            painted = true;
                        } else if self.textures.mark_requested(th) {
                            thumb_reqs.push(th.clone());
                        }
                    }
                    if !painted {
                        ui.painter().text(
                            tile_rect.center(),
                            Align2::CENTER_CENTER,
                            "📷",
                            egui::FontId::proportional(20.0),
                            p.text_muted,
                        );
                    }
                    if resp.hovered() {
                        ui.painter().rect_stroke(
                            tile_rect,
                            CornerRadius::same(8),
                            Stroke::new(2.0_f32, p.accent),
                            egui::StrokeKind::Inside,
                        );
                    }
                    if resp
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .clicked()
                    {
                        actions.open_lightbox_key = Some((
                            msg.media_hash.clone(),
                            msg.media_url.clone().or_else(|| msg.media_thumb_url.clone()),
                            msg.media_filename
                                .clone()
                                .unwrap_or_else(|| "image.jpg".into()),
                        ));
                    }
                    if let Some(ptr) = ui.input(|i| {
                        if i.pointer.secondary_clicked() {
                            i.pointer.interact_pos()
                        } else {
                            None
                        }
                    }) {
                        if tile_rect.contains(ptr) {
                            actions.open_menu = Some(((*msg).clone(), ptr));
                        }
                    }
                }
            });
            ui.add_space(gap);
        }

        for th in thumb_reqs {
            let _ = self.worker.cmd_tx.send(UiCommand::RequestThumbnail(th));
        }

        ui.label(RichText::new(footer_ts).size(10.5).color(p.text_muted));
    }

    fn render_info_drawer(&mut self, ctx: &egui::Context, tid: &str) {
        let p = self.palette;
        let thread_meta = self.threads.iter().find(|t| t.id == tid).cloned();
        let is_group = thread_meta.as_ref().map(|t| t.is_group).unwrap_or(false);
        let is_pinned = thread_meta.as_ref().map(|t| t.is_pinned).unwrap_or(false);
        let is_muted = thread_meta.as_ref().map(|t| t.is_muted).unwrap_or(false);
        let title = thread_meta
            .as_ref()
            .map(|t| t.name.clone())
            .unwrap_or_else(|| tid.to_string());

        let drawer_frame = Frame::new()
            .fill(p.sidebar_bg)
            .stroke(Stroke::new(1.0_f32, p.border))
            .inner_margin(Margin::symmetric(12, 12));

        let mut open_lb: Option<(Option<String>, Option<String>, String)> = None;
        let mut open_file: Option<(Option<String>, Option<String>, String)> = None;
        let mut save_file: Option<(Option<String>, Option<String>, String)> = None;

        egui::SidePanel::right("thread_info_drawer")
            .exact_width(290.0)
            .resizable(false)
            .frame(drawer_frame)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Thông tin hội thoại")
                            .size(15.0)
                            .strong()
                            .color(p.text_primary),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.small_button("✕").clicked() {
                            self.show_info_drawer = false;
                        }
                    });
                });
                ui.separator();
                ui.add_space(8.0);

                ui.vertical_centered(|ui| {
                    let (ava_r, _) = ui.allocate_exact_size(Vec2::splat(56.0), Sense::hover());
                    theme::draw_avatar(
                        ui,
                        ava_r.center(),
                        27.0,
                        tid,
                        &title,
                        is_group,
                        self.avatars.peek(tid),
                        p.sidebar_bg,
                    );
                    ui.add_space(6.0);
                    ui.label(RichText::new(&title).size(15.0).strong());
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        let pin_lbl = if is_pinned { "📌 Bỏ ghim" } else { "📌 Ghim" };
                        if ui.button(pin_lbl).clicked() {
                            let _ = self.worker.cmd_tx.send(UiCommand::SetThreadPinned {
                                thread_id: tid.to_string(),
                                pinned: !is_pinned,
                            });
                        }
                        let mute_lbl = if is_muted {
                            "🔔 Bật TB"
                        } else {
                            "🔕 Tắt TB"
                        };
                        if ui.button(mute_lbl).clicked() {
                            let _ = self.worker.cmd_tx.send(UiCommand::SetThreadMuted {
                                thread_id: tid.to_string(),
                                muted: !is_muted,
                            });
                        }
                    });
                });

                ui.add_space(10.0);
                ui.separator();
                ui.add_space(6.0);

                ui.horizontal(|ui| {
                    for (tab, label) in [
                        (InfoDrawerTab::Photos, "Ảnh"),
                        (InfoDrawerTab::Files, "Tệp"),
                        (InfoDrawerTab::Links, "Link"),
                    ] {
                        let active = self.info_drawer_tab == tab;
                        let btn = Button::new(RichText::new(label).size(12.5).color(if active {
                            Color32::WHITE
                        } else {
                            p.text_secondary
                        }))
                        .fill(if active { p.accent } else { p.input_bg })
                        .stroke(Stroke::NONE)
                        .corner_radius(CornerRadius::same(12));
                        if ui.add(btn).clicked() {
                            self.info_drawer_tab = tab;
                        }
                    }
                });
                ui.add_space(8.0);

                let items = self.thread_media.clone();
                egui::ScrollArea::vertical()
                    .id_salt("info_drawer_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| match self.info_drawer_tab {
                        InfoDrawerTab::Photos => {
                            let photos: Vec<&MessageRecord> =
                                items.iter().filter(|m| is_photo_msg(m)).collect();
                            if photos.is_empty() {
                                ui.label(
                                    RichText::new("Chưa có ảnh nào trong hội thoại này.")
                                        .small()
                                        .color(p.text_muted),
                                );
                            } else {
                                egui::Grid::new("drawer_photo_grid")
                                    .num_columns(3)
                                    .spacing(Vec2::splat(6.0))
                                    .show(ui, |ui| {
                                        for (idx, m) in photos.iter().enumerate() {
                                            if let Some(ref th) = m.thumb_hash {
                                                if let Some(tex) = self.textures.get(th) {
                                                    let resp = ui.add(
                                                        egui::Image::new((
                                                            tex.id(),
                                                            Vec2::splat(80.0),
                                                        ))
                                                        .sense(Sense::click())
                                                        .corner_radius(CornerRadius::same(6)),
                                                    );
                                                    if resp.clicked() {
                                                        open_lb = Some((
                                                            m.media_hash.clone(),
                                                            m.media_url.clone(),
                                                            m.media_filename
                                                                .clone()
                                                                .unwrap_or_else(|| {
                                                                    "image.jpg".into()
                                                                }),
                                                        ));
                                                    }
                                                } else {
                                                    if self.textures.mark_requested(th) {
                                                        let _ = self.worker.cmd_tx.send(
                                                            UiCommand::RequestThumbnail(th.clone()),
                                                        );
                                                    }
                                                    let _ = ui.allocate_exact_size(
                                                        Vec2::splat(80.0),
                                                        Sense::hover(),
                                                    );
                                                }
                                            } else if ui
                                                .add_sized(Vec2::splat(80.0), Button::new("📷"))
                                                .clicked()
                                            {
                                                open_lb = Some((
                                                    m.media_hash.clone(),
                                                    m.media_url.clone(),
                                                    "image.jpg".into(),
                                                ));
                                            }
                                            if idx % 3 == 2 {
                                                ui.end_row();
                                            }
                                        }
                                    });
                            }
                        }
                        InfoDrawerTab::Files => {
                            let files: Vec<&MessageRecord> =
                                items.iter().filter(|m| is_file_msg(m)).collect();
                            if files.is_empty() {
                                ui.label(
                                    RichText::new("Chưa có tệp nào trong hội thoại này.")
                                        .small()
                                        .color(p.text_muted),
                                );
                            } else {
                                for m in files {
                                    let fname = m
                                        .media_filename
                                        .clone()
                                        .unwrap_or_else(|| m.content.clone());
                                    let (ext, col) = theme::file_ext_badge(&fname);
                                    Frame::new()
                                        .fill(p.input_bg)
                                        .corner_radius(CornerRadius::same(8))
                                        .inner_margin(Margin::same(8))
                                        .show(ui, |ui| {
                                            ui.horizontal(|ui| {
                                                let (br, _) = ui.allocate_exact_size(
                                                    Vec2::new(32.0, 32.0),
                                                    Sense::hover(),
                                                );
                                                ui.painter().rect_filled(
                                                    br,
                                                    CornerRadius::same(6),
                                                    col,
                                                );
                                                ui.painter().text(
                                                    br.center(),
                                                    Align2::CENTER_CENTER,
                                                    ext,
                                                    egui::FontId::proportional(10.0),
                                                    Color32::WHITE,
                                                );
                                                ui.vertical(|ui| {
                                                    ui.label(
                                                        RichText::new(truncate_chars(&fname, 24))
                                                            .small()
                                                            .strong(),
                                                    );
                                                    ui.horizontal(|ui| {
                                                        if ui.small_button("Mở").clicked() {
                                                            open_file = Some((
                                                                m.media_hash.clone(),
                                                                m.media_url.clone(),
                                                                fname.clone(),
                                                            ));
                                                        }
                                                        if ui.small_button("Lưu").clicked() {
                                                            save_file = Some((
                                                                m.media_hash.clone(),
                                                                m.media_url.clone(),
                                                                fname.clone(),
                                                            ));
                                                        }
                                                    });
                                                });
                                            });
                                        });
                                    ui.add_space(4.0);
                                }
                            }
                        }
                        InfoDrawerTab::Links => {
                            let mut links: Vec<String> = Vec::new();
                            for m in &items {
                                for u in extract_urls(&m.content) {
                                    if !links.contains(&u) {
                                        links.push(u);
                                    }
                                }
                            }
                            if links.is_empty() {
                                ui.label(
                                    RichText::new("Chưa có liên kết nào trong hội thoại này.")
                                        .small()
                                        .color(p.text_muted),
                                );
                            } else {
                                for url in links {
                                    if ui
                                        .link(
                                            RichText::new(truncate_chars(&url, 38))
                                                .small()
                                                .color(p.accent),
                                        )
                                        .on_hover_text(&url)
                                        .clicked()
                                    {
                                        ctx.open_url(OpenUrl::new_tab(url));
                                    }
                                    ui.add_space(4.0);
                                }
                            }
                        }
                    });
            });

        if let Some((mh, url, title)) = open_lb {
            self.open_lightbox_for(mh, url, title);
        }
        if let Some((media_hash, fallback_url, filename)) = open_file {
            let _ = self.worker.cmd_tx.send(UiCommand::OpenAttachment {
                media_hash,
                fallback_url,
                filename,
            });
        }
        if let Some((media_hash, fallback_url, suggested)) = save_file {
            if let Some(dest) = rfd::FileDialog::new()
                .set_file_name(&suggested)
                .save_file()
            {
                let _ = self.worker.cmd_tx.send(UiCommand::SaveAttachmentToPath {
                    media_hash,
                    fallback_url,
                    dest_path: dest,
                });
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_bubble_body(
        &mut self,
        ui: &mut egui::Ui,
        msg: &MessageRecord,
        is_photo: bool,
        is_file: bool,
        time_str: &str,
        text_color: Color32,
        layout_plan: BubbleLayoutPlan,
        actions: &mut BubbleActions,
    ) {
        let p = self.palette;
        let ts_color = if msg.is_self && p.dark {
            Color32::from_rgba_unmultiplied(255, 255, 255, 165)
        } else {
            p.text_muted
        };
        let is_video = msg.msg_type == "chat.video.msg" || msg.msg_type.contains("video");
        let is_sticker = msg.msg_type == "chat.sticker";
        let is_poll = msg.msg_type == "group.poll"
            || msg
                .media_url
                .as_deref()
                .is_some_and(|u| u.starts_with("poll://"));
        let is_ecard = msg.msg_type.starts_with("chat.ecard")
            || msg.msg_type == "chat.birthday"
            || msg.msg_type == "chat.reminder";

        let mut drew_inline_ts = false;

        if is_poll {
            self.render_poll_card(ui, msg, text_color, actions);
        } else if is_ecard {
            self.render_ecard_card(ui, msg, text_color);
        } else if is_sticker {
            if let Some(ref th) = msg.thumb_hash {
                if let Some(tex) = self.textures.get(th) {
                    let disp = fit_size(tex.size_vec2(), Vec2::new(132.0, 132.0));
                    ui.image((tex.id(), disp));
                } else {
                    if self.textures.mark_requested(th) {
                        let _ = self
                            .worker
                            .cmd_tx
                            .send(UiCommand::RequestThumbnail(th.clone()));
                    }
                    ui.label(RichText::new("[Sticker]").color(text_color));
                }
            } else {
                ui.label(RichText::new("[Sticker Zalo]").color(text_color));
            }
        } else if is_photo {
            let best_url = msg
                .media_url
                .clone()
                .or_else(|| msg.media_thumb_url.clone());
            if let Some(ref th) = msg.thumb_hash {
                if let Some(tex) = self.textures.get(th) {
                    let disp = fit_size(tex.size_vec2(), Vec2::new(280.0, 260.0));
                    let click_resp = ui
                        .add(
                            egui::Image::new((tex.id(), disp))
                                .corner_radius(CornerRadius::same(10))
                                .sense(Sense::click()),
                        )
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .on_hover_text("Bấm để phóng to / xem ảnh gốc");
                    if click_resp.clicked() {
                        actions.open_lightbox_key = Some((
                            msg.media_hash.clone(),
                            best_url.clone(),
                            msg.media_filename
                                .clone()
                                .unwrap_or_else(|| "image.jpg".into()),
                        ));
                    }
                } else {
                    if self.textures.mark_requested(th) {
                        let _ = self
                            .worker
                            .cmd_tx
                            .send(UiCommand::RequestThumbnail(th.clone()));
                    }
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("Đang hiển thị ảnh...")
                                .small()
                                .color(text_color.gamma_multiply(0.75)),
                        );
                        if (msg.media_hash.is_some() || best_url.is_some())
                            && ui.small_button("Xem ảnh gốc").clicked()
                        {
                            actions.open_lightbox_key = Some((
                                msg.media_hash.clone(),
                                best_url.clone(),
                                msg.media_filename
                                    .clone()
                                    .unwrap_or_else(|| "image.jpg".into()),
                            ));
                        }
                    });
                }
            } else if msg.media_hash.is_some() || best_url.is_some() {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("📷 Hình ảnh").color(text_color));
                    if ui.small_button("Xem ảnh gốc").clicked() {
                        actions.open_lightbox_key = Some((
                            msg.media_hash.clone(),
                            best_url.clone(),
                            msg.media_filename
                                .clone()
                                .unwrap_or_else(|| "image.jpg".into()),
                        ));
                    }
                });
            } else {
                ui.label(RichText::new("📷 [Hình ảnh]").color(text_color));
            }
            let trimmed = msg.content.trim();
            if !trimmed.is_empty() && trimmed != "[Hình ảnh]" && trimmed != "[Ảnh GIF]" {
                ui.add_space(4.0);
                self.render_bubble_text_with_quote(ui, trimmed, msg.is_self, text_color);
            }
        } else if is_video {
            let fname = msg
                .media_filename
                .clone()
                .unwrap_or_else(|| "video.mp4".into());
            let sz_label = msg
                .media_size_bytes
                .map(format_bytes)
                .unwrap_or_else(|| msg.content.clone());

            let poster_size = if let Some(ref th) = msg.thumb_hash {
                if let Some(tex) = self.textures.get(th) {
                    fit_size(tex.size_vec2(), Vec2::new(260.0, 190.0))
                } else {
                    if self.textures.mark_requested(th) {
                        let _ = self
                            .worker
                            .cmd_tx
                            .send(UiCommand::RequestThumbnail(th.clone()));
                    }
                    Vec2::new(240.0, 138.0)
                }
            } else {
                Vec2::new(240.0, 138.0)
            };

            let (vrect, vclick) = ui.allocate_exact_size(poster_size, Sense::click());
            let vclick = vclick
                .on_hover_cursor(CursorIcon::PointingHand)
                .on_hover_text("Bấm để tải & phát video");
            if let Some(ref th) = msg.thumb_hash {
                if let Some(tex) = self.textures.peek(th) {
                    ui.painter().image(
                        tex.id(),
                        vrect,
                        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                        Color32::WHITE,
                    );
                } else {
                    ui.painter()
                        .rect_filled(vrect, CornerRadius::same(8), Color32::from_rgb(24, 32, 46));
                }
            } else {
                ui.painter()
                    .rect_filled(vrect, CornerRadius::same(8), Color32::from_rgb(24, 32, 46));
            }
            theme::draw_play_overlay(ui, vrect);

            if vclick.clicked() {
                actions.open_file_req =
                    Some((msg.media_hash.clone(), msg.media_url.clone(), fname.clone()));
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("{} ({})", msg.content, sz_label))
                        .small()
                        .color(text_color.gamma_multiply(0.85)),
                );
                if ui.small_button("Phát").clicked() {
                    actions.open_file_req =
                        Some((msg.media_hash.clone(), msg.media_url.clone(), fname.clone()));
                }
                if ui.small_button("Lưu").clicked() {
                    actions.save_file_req =
                        Some((msg.media_hash.clone(), msg.media_url.clone(), fname));
                }
            });
        } else if is_file {
            let fname = msg
                .media_filename
                .clone()
                .unwrap_or_else(|| msg.content.clone());
            let sz_label = msg.media_size_bytes.map(format_bytes).unwrap_or_else(|| {
                if msg.msg_type == "chat.voice" {
                    msg.content.clone()
                } else {
                    "Tệp đính kèm".into()
                }
            });
            let (ext_label, ext_color) = theme::file_ext_badge(&fname);

            ui.horizontal(|ui| {
                let (badge_r, _) = ui.allocate_exact_size(Vec2::new(42.0, 42.0), Sense::hover());
                ui.painter()
                    .rect_filled(badge_r, CornerRadius::same(8), ext_color);
                ui.painter().text(
                    badge_r.center(),
                    Align2::CENTER_CENTER,
                    ext_label,
                    egui::FontId::proportional(11.5),
                    Color32::WHITE,
                );
                ui.vertical(|ui| {
                    ui.label(
                        RichText::new(truncate_chars(&fname, 36))
                            .strong()
                            .color(text_color),
                    );
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(&sz_label)
                                .small()
                                .color(text_color.gamma_multiply(0.7)),
                        );
                        if ui.small_button("Mở").clicked() {
                            actions.open_file_req =
                                Some((msg.media_hash.clone(), msg.media_url.clone(), fname.clone()));
                        }
                        if ui.small_button("Lưu").clicked() {
                            actions.save_file_req =
                                Some((msg.media_hash.clone(), msg.media_url.clone(), fname));
                        }
                    });
                });
            });
        } else if layout_plan.inline_ts {
            let formatted = theme::format_zalo_emoticons(&msg.content);
            let inner_right = ui.max_rect().max.x;
            let text_resp = ui.add(
                egui::Label::new(RichText::new(&formatted).color(text_color))
                    .wrap()
                    .selectable(true),
            );
            ui.painter().text(
                Pos2::new(inner_right, text_resp.rect.max.y - 1.0),
                Align2::RIGHT_BOTTOM,
                time_str,
                egui::FontId::proportional(10.5),
                ts_color,
            );
            drew_inline_ts = true;
        } else {
            self.render_bubble_text_with_quote(ui, &msg.content, msg.is_self, text_color);
        }

        if msg.is_recalled {
            ui.add_space(2.0);
            ui.label(
                RichText::new("[Đã thu hồi — Anti-Recall lưu bản gốc]")
                    .italics()
                    .size(11.0)
                    .color(p.warn_amber),
            );
        }

        if !drew_inline_ts {
            ui.add_space(2.0);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(RichText::new(time_str).size(10.5).color(ts_color));
            });
        }
    }

    /// Measure the exact snug inner width (and inline-timestamp eligibility) for a bubble so
    /// outgoing right-aligned bubbles never balloon to `max_bubble_w` on short messages!
    fn measure_bubble_layout(
        &self,
        ui: &egui::Ui,
        msg: &MessageRecord,
        is_photo: bool,
        is_file: bool,
        ts_text: &str,
        max_bubble_w: f32,
    ) -> BubbleLayoutPlan {
        let is_video = msg.msg_type == "chat.video.msg" || msg.msg_type.contains("video");
        let is_sticker = msg.msg_type == "chat.sticker";
        let is_poll = msg.msg_type == "group.poll"
            || msg
                .media_url
                .as_deref()
                .is_some_and(|u| u.starts_with("poll://"));
        let is_ecard = msg.msg_type.starts_with("chat.ecard")
            || msg.msg_type == "chat.birthday"
            || msg.msg_type == "chat.reminder";

        let ts_w = ui.fonts(|f| {
            f.layout_no_wrap(
                ts_text.to_string(),
                egui::FontId::proportional(10.5),
                Color32::WHITE,
            )
            .size()
            .x
        });
        let recall_min = if msg.is_recalled { 235.0_f32 } else { 0.0_f32 };

        if is_poll {
            return BubbleLayoutPlan {
                inner_w: 310.0_f32.max(recall_min).min(max_bubble_w),
                inline_ts: false,
            };
        }
        if is_ecard {
            return BubbleLayoutPlan {
                inner_w: 276.0_f32.max(recall_min).min(max_bubble_w),
                inline_ts: false,
            };
        }
        if is_sticker {
            let w = msg
                .thumb_hash
                .as_deref()
                .and_then(|th| self.textures.peek(th))
                .map(|tex| fit_size(tex.size_vec2(), Vec2::new(132.0, 132.0)).x)
                .unwrap_or(104.0);
            return BubbleLayoutPlan {
                inner_w: w.max(ts_w + 10.0).max(recall_min).min(max_bubble_w),
                inline_ts: false,
            };
        }
        if is_photo {
            let img_w = msg
                .thumb_hash
                .as_deref()
                .and_then(|th| self.textures.peek(th))
                .map(|tex| fit_size(tex.size_vec2(), Vec2::new(280.0, 260.0)).x)
                .unwrap_or(210.0);
            let trimmed = msg.content.trim();
            let cap_w = if !trimmed.is_empty()
                && trimmed != "[Hình ảnh]"
                && trimmed != "[Ảnh GIF]"
            {
                measure_rich_or_plain_width(ui, trimmed, max_bubble_w)
            } else {
                0.0
            };
            return BubbleLayoutPlan {
                inner_w: img_w
                    .max(cap_w)
                    .max(ts_w + 16.0)
                    .max(recall_min)
                    .min(max_bubble_w),
                inline_ts: false,
            };
        }
        if is_video {
            let vw = msg
                .thumb_hash
                .as_deref()
                .and_then(|th| self.textures.peek(th))
                .map(|tex| fit_size(tex.size_vec2(), Vec2::new(260.0, 190.0)).x)
                .unwrap_or(240.0);
            return BubbleLayoutPlan {
                inner_w: vw.max(240.0).max(recall_min).min(max_bubble_w),
                inline_ts: false,
            };
        }
        if is_file {
            let fname = msg
                .media_filename
                .as_deref()
                .unwrap_or(msg.content.as_str());
            let body_font = egui::TextStyle::Body.resolve(ui.style());
            let fname_w = ui.fonts(|f| {
                f.layout_no_wrap(truncate_chars(fname, 36), body_font, Color32::WHITE)
                    .size()
                    .x
            });
            let w = (42.0 + 10.0 + fname_w.max(158.0) + 8.0)
                .max(216.0)
                .max(recall_min)
                .min(max_bubble_w);
            return BubbleLayoutPlan {
                inner_w: w,
                inline_ts: false,
            };
        }

        let formatted = theme::format_zalo_emoticons(&msg.content);
        if let Some((q_sender, q_text, body)) = split_quote_header(&formatted) {
            let q_font = egui::FontId::proportional(12.0);
            let q_w = ui.fonts(|f| {
                let sw = f
                    .layout_no_wrap(q_sender.to_string(), q_font.clone(), Color32::WHITE)
                    .size()
                    .x;
                let tw = f
                    .layout_no_wrap(truncate_chars(q_text, 120), q_font, Color32::WHITE)
                    .size()
                    .x;
                sw.max(tw) + 26.0
            });
            let body_w = measure_rich_or_plain_width(ui, body, max_bubble_w);
            return BubbleLayoutPlan {
                inner_w: q_w
                    .max(body_w)
                    .max(ts_w + 10.0)
                    .max(recall_min)
                    .clamp(120.0, max_bubble_w),
                inline_ts: false,
            };
        }

        if is_pure_plain_text(&formatted) {
            let mut plan = measure_plain_bubble_width(ui, &formatted, ts_text, max_bubble_w);
            if msg.is_recalled {
                plan.inline_ts = false;
                plan.inner_w = plan.inner_w.max(recall_min).min(max_bubble_w);
            }
            return plan;
        }

        let rich_w = measure_rich_or_plain_width(ui, &formatted, max_bubble_w);
        BubbleLayoutPlan {
            inner_w: rich_w
                .max(ts_w + 10.0)
                .max(recall_min)
                .clamp(56.0, max_bubble_w),
            inline_ts: false,
        }
    }

    /// Resolve the best human-readable name for a user who reacted to a message.
    fn resolve_reaction_actor_name(&self, uid: &str, stored_name: &str) -> String {
        let clean_uid = uid.trim();
        let clean_name = stored_name.trim();
        if clean_uid == "self"
            || (!self.uid.is_empty() && clean_uid == self.uid)
            || clean_name == "Bạn"
        {
            return "Bạn".to_string();
        }
        if !clean_uid.is_empty() {
            if let Some(c) = self
                .contacts
                .iter()
                .find(|t| !t.is_group && t.id == clean_uid && !t.name.trim().is_empty())
            {
                return c.name.clone();
            }
            if let Some(t) = self
                .threads
                .iter()
                .find(|t| !t.is_group && t.id == clean_uid && !t.name.trim().is_empty())
            {
                return t.name.clone();
            }
        }
        if !clean_name.is_empty() {
            return clean_name.to_string();
        }
        if !clean_uid.is_empty() {
            return format!("Người dùng #{clean_uid}");
        }
        "Ai đó".to_string()
    }

    /// Render sleek elevated reaction pills overlapping the bottom edge of a message bubble,
    /// with a rich hover tooltip listing everyone who reacted (and click-to-react `+1`).
    #[allow(clippy::too_many_arguments)]
    fn render_floating_reaction_pills(
        &mut self,
        ui: &mut egui::Ui,
        msg: &MessageRecord,
        reactions: &[ReactionSummary],
        bubble_rect: Rect,
        feed_rect: Rect,
        max_bubble_w: f32,
        actions: &mut BubbleActions,
    ) -> Option<Rect> {
        if reactions.is_empty() || bubble_rect == Rect::NOTHING {
            return None;
        }
        let p = self.palette;
        let strip_h = 23.0;
        let strip_top = bubble_rect.max.y - 8.0;
        let strip_rect = if msg.is_self {
            let max_x = (bubble_rect.max.x - 8.0).min(feed_rect.max.x - 8.0);
            let min_x = (max_x - max_bubble_w).max(feed_rect.min.x + 36.0);
            Rect::from_min_max(Pos2::new(min_x, strip_top), Pos2::new(max_x, strip_top + strip_h))
        } else {
            let min_x = (bubble_rect.min.x + 10.0).max(feed_rect.min.x + 36.0);
            let max_x = (min_x + max_bubble_w).min(feed_rect.max.x - 12.0);
            Rect::from_min_max(Pos2::new(min_x, strip_top), Pos2::new(max_x, strip_top + strip_h))
        };

        let mut req_cps: Vec<String> = Vec::new();
        let mut union_rect = Rect::NOTHING;

        let pill_layout = if msg.is_self {
            Layout::right_to_left(Align::Center)
        } else {
            Layout::left_to_right(Align::Center)
        };

        let pill_fill = if p.dark {
            Color32::from_rgb(
                p.surface_bg.r().saturating_add(8),
                p.surface_bg.g().saturating_add(10),
                p.surface_bg.b().saturating_add(12),
            )
        } else {
            p.surface_bg
        };

        ui.scope_builder(
            UiBuilder::new().max_rect(strip_rect).layout(pill_layout),
            |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                for summary in reactions {
                    let (glyph, col) = theme::reaction_style(&summary.key);
                    let label_vi = theme::reaction_label(&summary.key);
                    let cp = emoji::reaction_to_codepoint(&summary.key);
                    if !self.emoji_textures.contains_key(cp) {
                        req_cps.push(cp.to_string());
                    }

                    let pill_resp = Frame::new()
                        .fill(pill_fill)
                        .stroke(Stroke::new(1.5_f32, p.chat_bg))
                        .corner_radius(CornerRadius::same(11))
                        .inner_margin(Margin::symmetric(7, 2))
                        .shadow(Shadow {
                            offset: [0, 1],
                            blur: 4,
                            spread: 0,
                            color: Color32::from_black_alpha(if p.dark { 70 } else { 26 }),
                        })
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 3.0;
                                if let Some(tex) = self.emoji_textures.get(cp) {
                                    ui.image((tex.id(), Vec2::splat(13.5)));
                                    ui.label(
                                        RichText::new(format!("{}", summary.count))
                                            .size(11.0)
                                            .strong()
                                            .color(col),
                                    );
                                } else {
                                    ui.label(
                                        RichText::new(format!("{glyph} {}", summary.count))
                                            .size(11.0)
                                            .strong()
                                            .color(col),
                                    );
                                }
                            });
                        })
                        .response
                        .interact(Sense::click())
                        .on_hover_cursor(CursorIcon::PointingHand);

                    if pill_resp.hovered() {
                        ui.painter().rect_stroke(
                            pill_resp.rect,
                            CornerRadius::same(11),
                            Stroke::new(1.0_f32, col.gamma_multiply(0.75)),
                            egui::StrokeKind::Inside,
                        );
                    }

                    // Rich hover tooltip showing WHO reacted!
                    let resolved_users: Vec<(String, String, i64)> = summary
                        .users
                        .iter()
                        .map(|u| {
                            let display = self.resolve_reaction_actor_name(&u.uid, &u.name);
                            let color_seed = if u.uid.is_empty() {
                                display.clone()
                            } else {
                                u.uid.clone()
                            };
                            (color_seed, display, u.count)
                        })
                        .collect();
                    let recorded_sum: i64 = summary.users.iter().map(|u| u.count).sum();
                    let legacy_rem = (summary.count - recorded_sum).max(0);
                    let tex_id_opt = self.emoji_textures.get(cp).map(|t| t.id());
                    let total_count = summary.count;

                    pill_resp.clone().on_hover_ui(|ui| {
                        ui.set_min_width(140.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 5.0;
                            if let Some(tid) = tex_id_opt {
                                ui.image((tid, Vec2::splat(15.0)));
                            } else {
                                ui.label(RichText::new(glyph).size(13.0).color(col));
                            }
                            ui.label(
                                RichText::new(label_vi)
                                    .size(12.5)
                                    .strong()
                                    .color(p.text_primary),
                            );
                            ui.label(
                                RichText::new(format!("({total_count})"))
                                    .size(11.5)
                                    .color(p.text_muted),
                            );
                        });
                        ui.separator();
                        if resolved_users.is_empty() {
                            ui.label(
                                RichText::new("Chưa có tên người thả (dữ liệu từ bản cũ)")
                                    .size(11.5)
                                    .italics()
                                    .color(p.text_muted),
                            );
                        } else {
                            for (seed, name, cnt) in &resolved_users {
                                ui.horizontal(|ui| {
                                    let (dot_r, _) =
                                        ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
                                    ui.painter().circle_filled(
                                        dot_r.center(),
                                        4.0,
                                        theme::avatar_color_for(seed),
                                    );
                                    ui.label(
                                        RichText::new(name)
                                            .size(12.0)
                                            .color(p.text_primary),
                                    );
                                    if *cnt > 1 {
                                        ui.label(
                                            RichText::new(format!("×{cnt}"))
                                                .size(11.0)
                                                .strong()
                                                .color(col),
                                        );
                                    }
                                });
                            }
                            if legacy_rem > 0 {
                                ui.label(
                                    RichText::new(format!("+ {legacy_rem} lượt trước đó"))
                                        .size(11.0)
                                        .italics()
                                        .color(p.text_muted),
                                );
                            }
                        }
                        ui.add_space(2.0);
                        ui.label(
                            RichText::new("Bấm để thả thêm")
                                .size(10.5)
                                .color(p.text_muted),
                        );
                    });

                    if pill_resp.clicked() {
                        actions.send_reaction = Some((msg.clone(), summary.key.clone()));
                    }
                    union_rect = if union_rect == Rect::NOTHING {
                        pill_resp.rect
                    } else {
                        union_rect.union(pill_resp.rect)
                    };
                }
            },
        );

        for cp in req_cps {
            self.ensure_emoji_requested(&cp);
        }
        (union_rect != Rect::NOTHING).then_some(union_rect)
    }

    fn render_bubble_action_strip(
        &mut self,
        ui: &mut egui::Ui,
        msg: &MessageRecord,
        actions: &mut BubbleActions,
    ) -> Rect {
        let p = self.palette;
        let mut req_cps: Vec<String> = Vec::new();
        let frame_out = Frame::new()
            .fill(p.surface_bg)
            .stroke(Stroke::new(1.0_f32, p.border))
            .corner_radius(CornerRadius::same(14))
            .inner_margin(Margin::symmetric(6, 3))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    // Quick 6-emoji Zalo reaction bar right on hover!
                    for r in ZALO_REACTIONS {
                        let cp = emoji::reaction_to_codepoint(r.key);
                        let clicked = if let Some(tex) = self.emoji_textures.get(cp) {
                            let (er, eresp) =
                                ui.allocate_exact_size(Vec2::splat(20.0), Sense::click());
                            let sz = if eresp.hovered() { 18.0 } else { 15.0 };
                            let img_r = Rect::from_center_size(er.center(), Vec2::splat(sz));
                            ui.painter().image(
                                tex.id(),
                                img_r,
                                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                                Color32::WHITE,
                            );
                            eresp
                                .on_hover_cursor(CursorIcon::PointingHand)
                                .on_hover_text(r.label)
                                .clicked()
                        } else {
                            req_cps.push(cp.to_string());
                            let (glyph, col) = theme::reaction_style(r.key);
                            ui.add(
                                Button::new(RichText::new(glyph).size(13.0).color(col))
                                    .fill(Color32::TRANSPARENT)
                                    .frame(false)
                                    .min_size(Vec2::splat(20.0)),
                            )
                            .on_hover_cursor(CursorIcon::PointingHand)
                            .on_hover_text(r.label)
                            .clicked()
                        };
                        if clicked {
                            actions.send_reaction = Some((msg.clone(), r.key.to_string()));
                        }
                    }

                    ui.add_space(2.0);
                    let reply_btn = Button::new(RichText::new("↩").size(12.5).color(p.text_secondary))
                        .fill(Color32::TRANSPARENT)
                        .frame(false);
                    if ui
                        .add(reply_btn)
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .on_hover_text("Trả lời tin nhắn này")
                        .clicked()
                    {
                        actions.reply_quote = Some(QuoteRef {
                            msg_id: msg.msg_id.clone(),
                            sender_id: msg.sender_id.clone(),
                            sender_name: msg.sender_name.clone(),
                            text: msg.content.clone(),
                            ts_ms: msg.ts_ms,
                        });
                    }

                    let more_btn = Button::new(RichText::new("⋯").size(13.5).color(p.text_secondary))
                        .fill(Color32::TRANSPARENT)
                        .frame(false);
                    let more_resp = ui
                        .add(more_btn)
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .on_hover_text("Thêm thao tác (hoặc chuột phải)");
                    if more_resp.clicked() {
                        actions.open_menu = Some((msg.clone(), more_resp.rect.left_bottom()));
                    }
                });
            });
        for cp in req_cps {
            self.ensure_emoji_requested(&cp);
        }
        frame_out.response.rect
    }

    /// Sleek Zalo PC-style floating Popover for Color Twemoji (categorized 8-col grid)
    /// & Zalo Stickers (Củ hành instant pack + keyword search 4-col grid).
    fn render_emoji_sticker_popover(&mut self, ctx: &egui::Context) {
        if !self.show_emoji_picker {
            return;
        }
        let Some(tid) = self.selected_thread.clone() else {
            self.show_emoji_picker = false;
            return;
        };
        let is_group = self
            .threads
            .iter()
            .find(|t| t.id == tid)
            .map(|t| t.is_group)
            .unwrap_or(false);
        let p = self.palette;

        let pop_w = 368.0_f32;
        let pop_h = 360.0_f32;
        let screen = ctx.screen_rect();
        let anchor = self
            .emoji_btn_anchor
            .unwrap_or_else(|| Pos2::new(screen.center().x - pop_w * 0.5, screen.max.y - 120.0));
        let pos_x = anchor.x.clamp(screen.min.x + 12.0, (screen.max.x - pop_w - 12.0).max(12.0));
        let pos_y = (anchor.y - pop_h - 10.0).clamp(screen.min.y + 12.0, (screen.max.y - pop_h - 12.0).max(12.0));

        let mut sticker_search_req: Option<String> = None;
        let mut sticker_send_req: Option<StickerPreview> = None;
        let mut close_it = false;

        let area_resp = egui::Area::new(Id::new("emoji_sticker_popover"))
            .order(egui::Order::Foreground)
            .fixed_pos(Pos2::new(pos_x, pos_y))
            .show(ctx, |ui| {
                Frame::new()
                    .fill(p.surface_bg)
                    .stroke(Stroke::new(1.0_f32, p.border))
                    .corner_radius(CornerRadius::same(14))
                    .shadow(egui::epaint::Shadow {
                        offset: [0, 8],
                        blur: 24,
                        spread: 0,
                        color: Color32::from_black_alpha(if p.dark { 150 } else { 55 }),
                    })
                    .inner_margin(Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_width(pop_w - 24.0);
                        ui.set_height(pop_h - 24.0);

                        // Top segmented tabs: Emoji màu | Sticker Zalo
                        ui.horizontal(|ui| {
                            for (tab, lbl) in [
                                (PickerTab::Emoji, "😊 Emoji màu"),
                                (PickerTab::Sticker, "✨ Sticker Zalo"),
                            ] {
                                let active = self.picker_tab == tab;
                                let btn = Button::new(
                                    RichText::new(lbl).size(13.0).strong().color(if active {
                                        Color32::WHITE
                                    } else {
                                        p.text_primary
                                    }),
                                )
                                .fill(if active { p.accent } else { p.input_bg })
                                .corner_radius(CornerRadius::same(10));
                                if ui.add(btn).clicked() {
                                    self.picker_tab = tab;
                                    if tab == PickerTab::Sticker && !self.sticker_initial_loaded {
                                        sticker_search_req = Some("Củ hành".into());
                                    }
                                }
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui.small_button("✕").clicked() {
                                    close_it = true;
                                }
                            });
                        });
                        ui.add_space(6.0);
                        ui.separator();
                        ui.add_space(6.0);

                        match self.picker_tab {
                            PickerTab::Emoji => {
                                // Category pill row
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 4.0;
                                    for (cat, lbl) in [
                                        (EmojiCategory::Faces, "Mặt cười"),
                                        (EmojiCategory::Gestures, "Cử chỉ"),
                                        (EmojiCategory::Hearts, "Cảm xúc"),
                                        (EmojiCategory::Objects, "Biểu tượng"),
                                    ] {
                                        let active = self.emoji_category == cat;
                                        let btn = Button::new(RichText::new(lbl).small().color(
                                            if active {
                                                Color32::WHITE
                                            } else {
                                                p.text_secondary
                                            },
                                        ))
                                        .fill(if active { p.accent } else { p.input_bg })
                                        .stroke(Stroke::NONE)
                                        .corner_radius(CornerRadius::same(12));
                                        if ui.add(btn).clicked() {
                                            self.emoji_category = cat;
                                        }
                                    }
                                });
                                ui.add_space(8.0);

                                // Compact 8-column scrollable grid of 38x38 hover tiles with 26x26 color Twemoji
                                let list = self.emoji_category.emojis();
                                egui::ScrollArea::vertical()
                                    .id_salt(("emoji_grid_scroll", self.emoji_category as u8))
                                    .max_height(246.0)
                                    .auto_shrink([false, false])
                                    .show(ui, |ui| {
                                        egui::Grid::new("emoji_popover_grid")
                                            .num_columns(8)
                                            .spacing(Vec2::splat(4.0))
                                            .show(ui, |ui| {
                                                for (idx, &em) in list.iter().enumerate() {
                                                    let (tile_rect, resp) = ui.allocate_exact_size(
                                                        Vec2::splat(38.0),
                                                        Sense::click(),
                                                    );
                                                    let resp = resp
                                                        .on_hover_cursor(CursorIcon::PointingHand);
                                                    if resp.hovered() {
                                                        ui.painter().rect_filled(
                                                            tile_rect,
                                                            CornerRadius::same(8),
                                                            p.sidebar_hover,
                                                        );
                                                    }
                                                    let mut drew_png = false;
                                                    if let Some(cp) =
                                                        emoji::emoji_to_twemoji_codepoint(em)
                                                    {
                                                        self.ensure_emoji_requested(&cp);
                                                        if let Some(tex) =
                                                            self.emoji_textures.get(&cp)
                                                        {
                                                            let img_rect = Rect::from_center_size(
                                                                tile_rect.center(),
                                                                Vec2::splat(26.0),
                                                            );
                                                            ui.painter().image(
                                                                tex.id(),
                                                                img_rect,
                                                                Rect::from_min_max(
                                                                    Pos2::ZERO,
                                                                    Pos2::new(1.0, 1.0),
                                                                ),
                                                                Color32::WHITE,
                                                            );
                                                            drew_png = true;
                                                        }
                                                    }
                                                    if !drew_png {
                                                        ui.painter().text(
                                                            tile_rect.center(),
                                                            Align2::CENTER_CENTER,
                                                            em,
                                                            egui::FontId::proportional(20.0),
                                                            p.text_primary,
                                                        );
                                                    }
                                                    if resp.clicked() {
                                                        self.composer.push_str(em);
                                                    }
                                                    if idx % 8 == 7 {
                                                        ui.end_row();
                                                    }
                                                }
                                            });
                                    });
                            }
                            PickerTab::Sticker => {
                                // Search input row
                                ui.horizontal(|ui| {
                                    let edit = ui.add(
                                        TextEdit::singleline(&mut self.sticker_query)
                                            .desired_width((ui.available_width() - 56.0).max(160.0))
                                            .hint_text("Tìm sticker Zalo (vd: haha, yêu)..."),
                                    );
                                    let enter_pressed = edit.lost_focus()
                                        && ui.input(|i| i.key_pressed(Key::Enter));
                                    if ui
                                        .add(
                                            Button::new(RichText::new("Tìm").color(Color32::WHITE))
                                                .fill(p.accent),
                                        )
                                        .clicked()
                                        || enter_pressed
                                    {
                                        sticker_search_req = Some(self.sticker_query.clone());
                                    }
                                });
                                ui.add_space(5.0);

                                // Quick keyword chips
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
                                    for &kw in STICKER_QUICK_KEYWORDS {
                                        let active = self
                                            .sticker_query
                                            .eq_ignore_ascii_case(kw);
                                        let btn = Button::new(RichText::new(kw).small().color(
                                            if active {
                                                Color32::WHITE
                                            } else {
                                                p.text_secondary
                                            },
                                        ))
                                        .fill(if active { p.accent } else { p.input_bg })
                                        .stroke(Stroke::NONE)
                                        .corner_radius(CornerRadius::same(10));
                                        if ui.add(btn).clicked() {
                                            sticker_search_req = Some(kw.to_string());
                                        }
                                    }
                                });
                                ui.add_space(6.0);

                                if self.sticker_loading {
                                    ui.vertical_centered(|ui| {
                                        ui.add_space(40.0);
                                        ui.label(
                                            RichText::new("Đang tải sticker Zalo...")
                                                .small()
                                                .color(p.text_muted),
                                        );
                                    });
                                } else if self.sticker_results.is_empty() {
                                    ui.vertical_centered(|ui| {
                                        ui.add_space(40.0);
                                        if ui.button("Tải bộ Sticker Củ Hành").clicked() {
                                            sticker_search_req = Some("Củ hành".into());
                                        }
                                    });
                                } else {
                                    let snapshot = self.sticker_results.clone();
                                    egui::ScrollArea::vertical()
                                        .id_salt("sticker_popover_grid_scroll")
                                        .max_height(206.0)
                                        .auto_shrink([false, false])
                                        .show(ui, |ui| {
                                            egui::Grid::new("sticker_popover_grid")
                                                .num_columns(4)
                                                .spacing(Vec2::splat(6.0))
                                                .show(ui, |ui| {
                                                    for (idx, item) in snapshot.into_iter().enumerate() {
                                                        let (tile_rect, resp) = ui
                                                            .allocate_exact_size(
                                                                Vec2::splat(78.0),
                                                                Sense::click(),
                                                            );
                                                        let resp = resp
                                                            .on_hover_cursor(
                                                                CursorIcon::PointingHand,
                                                            )
                                                            .on_hover_text("Bấm để gửi sticker");
                                                        let tile_bg = if resp.hovered() {
                                                            p.sidebar_hover
                                                        } else {
                                                            p.input_bg.gamma_multiply(0.55)
                                                        };
                                                        ui.painter().rect_filled(
                                                            tile_rect,
                                                            CornerRadius::same(10),
                                                            tile_bg,
                                                        );
                                                        if let Some(ref th) = item.thumb_hash {
                                                            if let Some(tex) = self.textures.get(th) {
                                                                let sz = fit_size(
                                                                    tex.size_vec2(),
                                                                    Vec2::splat(68.0),
                                                                );
                                                                let img_rect =
                                                                    Rect::from_center_size(
                                                                        tile_rect.center(),
                                                                        sz,
                                                                    );
                                                                ui.painter().image(
                                                                    tex.id(),
                                                                    img_rect,
                                                                    Rect::from_min_max(
                                                                        Pos2::ZERO,
                                                                        Pos2::new(1.0, 1.0),
                                                                    ),
                                                                    Color32::WHITE,
                                                                );
                                                            } else {
                                                                if self.textures.mark_requested(th) {
                                                                    let _ = self.worker.cmd_tx.send(
                                                                        UiCommand::RequestThumbnail(
                                                                            th.clone(),
                                                                        ),
                                                                    );
                                                                }
                                                                ui.painter().text(
                                                                    tile_rect.center(),
                                                                    Align2::CENTER_CENTER,
                                                                    "…",
                                                                    egui::FontId::proportional(14.0),
                                                                    p.text_muted,
                                                                );
                                                            }
                                                        } else {
                                                            ui.painter().text(
                                                                tile_rect.center(),
                                                                Align2::CENTER_CENTER,
                                                                format!("#{}", item.info.id),
                                                                egui::FontId::proportional(11.0),
                                                                p.text_muted,
                                                            );
                                                        }
                                                        if resp.clicked() {
                                                            sticker_send_req = Some(item);
                                                        }
                                                        if idx % 4 == 3 {
                                                            ui.end_row();
                                                        }
                                                    }
                                                });
                                        });
                                }
                            }
                        }
                    });
            });

        // Click outside popover closes it cleanly (skip the frame it just opened)
        if self.emoji_picker_just_opened {
            self.emoji_picker_just_opened = false;
        } else if let Some(ptr) = ctx.input(|i| {
            if i.pointer.primary_clicked() {
                i.pointer.interact_pos()
            } else {
                None
            }
        }) {
            let on_toggle_btn = self.emoji_btn_anchor.is_some_and(|a| {
                Rect::from_min_size(a, Vec2::new(130.0, 32.0)).contains(ptr)
            });
            if !area_resp.response.rect.contains(ptr) && !on_toggle_btn {
                close_it = true;
            }
        }

        if let Some(kw) = sticker_search_req {
            self.trigger_sticker_search(&kw);
        }
        if let Some(item) = sticker_send_req {
            let _ = self.worker.cmd_tx.send(UiCommand::SendSticker {
                thread_id: tid,
                is_group,
                sticker: item.info,
                thumb_hash: item.thumb_hash,
            });
            self.show_emoji_picker = false;
            self.force_scroll_bottom = true;
            self.near_bottom = true;
        }
        if close_it {
            self.show_emoji_picker = false;
        }
    }

    /// Full Zalo PC floating Context Menu for any message bubble (triggered via Right-Click OR `⋯` button).
    fn render_msg_context_menu(&mut self, ctx: &egui::Context) {
        let Some((msg, tid, is_group, raw_pos)) = self.msg_menu.clone() else {
            return;
        };
        let p = self.palette;
        let is_photo = is_photo_msg(&msg);
        let is_file = is_file_msg(&msg);
        let is_video = msg.msg_type == "chat.video.msg" || msg.msg_type.contains("video");
        let is_sticker = msg.msg_type == "chat.sticker";
        let urls = extract_urls(&msg.content);
        let can_edit = msg.is_self
            && !msg.is_recalled
            && !is_photo
            && !is_file
            && !is_video
            && !is_sticker
            && !msg.content.trim().is_empty()
            && !msg.msg_id.starts_with("local_");

        let menu_w = 248.0_f32;
        let est_h = 340.0_f32;
        let screen = ctx.screen_rect();
        let pos_x = raw_pos
            .x
            .clamp(screen.min.x + 8.0, (screen.max.x - menu_w - 8.0).max(8.0));
        let pos_y = raw_pos
            .y
            .clamp(screen.min.y + 8.0, (screen.max.y - est_h - 8.0).max(8.0));

        let mut close_menu = false;
        let area_resp = egui::Area::new(Id::new("zalo_msg_context_menu"))
            .order(egui::Order::Foreground)
            .fixed_pos(Pos2::new(pos_x, pos_y))
            .show(ctx, |ui| {
                Frame::new()
                    .fill(p.surface_bg)
                    .stroke(Stroke::new(1.0_f32, p.border))
                    .corner_radius(CornerRadius::same(12))
                    .shadow(egui::epaint::Shadow {
                        offset: [0, 6],
                        blur: 18,
                        spread: 0,
                        color: Color32::from_black_alpha(if p.dark { 150 } else { 55 }),
                    })
                    .inner_margin(Margin::same(8))
                    .show(ui, |ui| {
                        ui.set_width(menu_w - 16.0);

                        // Row 1: Full-color 6 Zalo Twemoji reactions
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            for r in ZALO_REACTIONS {
                                let cp = emoji::reaction_to_codepoint(r.key);
                                self.ensure_emoji_requested(cp);
                                let (tile, resp) =
                                    ui.allocate_exact_size(Vec2::splat(30.0), Sense::click());
                                let resp = resp
                                    .on_hover_cursor(CursorIcon::PointingHand)
                                    .on_hover_text(r.label);
                                if resp.hovered() {
                                    ui.painter().circle_filled(
                                        tile.center(),
                                        15.0,
                                        p.sidebar_hover,
                                    );
                                }
                                if let Some(tex) = self.emoji_textures.get(cp) {
                                    let ir =
                                        Rect::from_center_size(tile.center(), Vec2::splat(22.0));
                                    ui.painter().image(
                                        tex.id(),
                                        ir,
                                        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                                        Color32::WHITE,
                                    );
                                } else {
                                    let (glyph, col) = theme::reaction_style(r.key);
                                    ui.painter().text(
                                        tile.center(),
                                        Align2::CENTER_CENTER,
                                        glyph,
                                        egui::FontId::proportional(16.0),
                                        col,
                                    );
                                }
                                if resp.clicked() {
                                    let _ = self.worker.cmd_tx.send(UiCommand::SendReaction {
                                        thread_id: tid.clone(),
                                        is_group,
                                        msg_id: msg.msg_id.clone(),
                                        cli_msg_id: msg.cli_msg_id.clone(),
                                        reaction_key: r.key.to_string(),
                                    });
                                    close_menu = true;
                                }
                            }
                        });
                        ui.separator();

                        let menu_item = |ui: &mut egui::Ui, label: &str, color: Color32| -> bool {
                            let btn = Button::new(RichText::new(label).size(13.0).color(color))
                                .fill(Color32::TRANSPARENT)
                                .stroke(Stroke::NONE)
                                .min_size(Vec2::new(ui.available_width(), 28.0));
                            ui.with_layout(Layout::top_down_justified(Align::LEFT), |ui| {
                                ui.add(btn).clicked()
                            })
                            .inner
                        };

                        if menu_item(ui, "↩  Trả lời tin nhắn", p.text_primary) {
                            self.pending_edit = None;
                            self.pending_reply = Some(QuoteRef {
                                msg_id: msg.msg_id.clone(),
                                sender_id: msg.sender_id.clone(),
                                sender_name: msg.sender_name.clone(),
                                text: msg.content.clone(),
                                ts_ms: msg.ts_ms,
                            });
                            ctx.memory_mut(|m| m.request_focus(Id::new("chat_composer_input")));
                            close_menu = true;
                        }
                        if menu_item(ui, "↪  Chuyển tiếp...", p.text_primary) {
                            self.forward_modal_msg = Some(msg.clone());
                            self.forward_search.clear();
                            close_menu = true;
                        }
                        if !msg.content.trim().is_empty()
                            && menu_item(ui, "📋  Sao chép nội dung", p.text_primary)
                        {
                            ctx.copy_text(msg.content.clone());
                            self.status_banner = "Đã sao chép nội dung tin nhắn.".into();
                            close_menu = true;
                        }
                        if is_photo
                            && menu_item(ui, "🖼  Sao chép hình ảnh", p.text_primary)
                        {
                            let _ = self.worker.cmd_tx.send(UiCommand::CopyImageToClipboard {
                                media_hash: msg.media_hash.clone(),
                                fallback_url: msg
                                    .media_url
                                    .clone()
                                    .or_else(|| msg.media_thumb_url.clone()),
                            });
                            close_menu = true;
                        }
                        if let Some(first_url) = urls.first() {
                            if menu_item(ui, "🌐  Mở liên kết trong trình duyệt", p.accent) {
                                ctx.open_url(OpenUrl::new_tab(first_url.clone()));
                                close_menu = true;
                            }
                            if menu_item(ui, "🔗  Sao chép liên kết", p.text_primary) {
                                ctx.copy_text(first_url.clone());
                                self.status_banner = "Đã sao chép liên kết.".into();
                                close_menu = true;
                            }
                        }
                        let is_starred = self.starred_ids.contains(&msg.msg_id);
                        let star_lbl = if is_starred {
                            "✕  Bỏ lưu Việc cần làm"
                        } else {
                            "⭐  Lưu vào Việc cần làm (Dashboard)"
                        };
                        if menu_item(ui, star_lbl, if is_starred { p.warn_amber } else { p.text_primary }) {
                            let _ = self.worker.cmd_tx.send(UiCommand::SetMessageStarred {
                                msg_id: msg.msg_id.clone(),
                                starred: !is_starred,
                            });
                            close_menu = true;
                        }
                        if menu_item(ui, "📌  Ghim tin nhắn", p.text_primary) {
                            let _ = self.worker.cmd_tx.send(UiCommand::PinMessage {
                                thread_id: tid.clone(),
                                is_group,
                                msg: Box::new(msg.clone()),
                            });
                            close_menu = true;
                        }

                        if is_photo || is_file || is_video {
                            ui.separator();
                            let fname = msg.media_filename.clone().unwrap_or_else(|| {
                                if is_photo {
                                    "image.jpg".into()
                                } else if is_video {
                                    "video.mp4".into()
                                } else {
                                    "attachment.bin".into()
                                }
                            });
                            let best_url = msg
                                .media_url
                                .clone()
                                .or_else(|| msg.media_thumb_url.clone());
                            if is_photo
                                && menu_item(ui, "🔍  Xem ảnh gốc (Lightbox)", p.text_primary)
                            {
                                self.open_lightbox_for(
                                    msg.media_hash.clone(),
                                    best_url.clone(),
                                    fname.clone(),
                                );
                                close_menu = true;
                            }
                            if (is_file || is_video)
                                && menu_item(ui, "▶  Mở / Phát tệp ngay", p.text_primary)
                            {
                                let _ = self.worker.cmd_tx.send(UiCommand::OpenAttachment {
                                    media_hash: msg.media_hash.clone(),
                                    fallback_url: best_url.clone(),
                                    filename: fname.clone(),
                                });
                                close_menu = true;
                            }
                            if menu_item(ui, "💾  Lưu ra máy...", p.text_primary) {
                                if let Some(dest) = rfd::FileDialog::new()
                                    .set_file_name(&fname)
                                    .save_file()
                                {
                                    let _ = self.worker.cmd_tx.send(
                                        UiCommand::SaveAttachmentToPath {
                                            media_hash: msg.media_hash.clone(),
                                            fallback_url: best_url,
                                            dest_path: dest,
                                        },
                                    );
                                }
                                close_menu = true;
                            }
                        }

                        ui.separator();
                        if can_edit && menu_item(ui, "✏  Sửa tin nhắn", p.text_primary) {
                            self.pending_reply = None;
                            self.composer = msg.content.clone();
                            self.pending_edit = Some(msg.clone());
                            ctx.memory_mut(|m| m.request_focus(Id::new("chat_composer_input")));
                            close_menu = true;
                        }
                        if msg.is_self
                            && !msg.is_recalled
                            && menu_item(
                                ui,
                                "↩  Thu hồi với mọi người",
                                Color32::from_rgb(234, 88, 12),
                            )
                        {
                            let _ = self.worker.cmd_tx.send(UiCommand::UndoMessage {
                                thread_id: tid.clone(),
                                is_group,
                                msg_id: msg.msg_id.clone(),
                                cli_msg_id: msg.cli_msg_id.clone(),
                            });
                            close_menu = true;
                        }
                        if menu_item(ui, "🗑  Xóa chỉ ở phía tôi", p.badge_red) {
                            let _ = self.worker.cmd_tx.send(UiCommand::DeleteMessageForMe {
                                thread_id: tid.clone(),
                                is_group,
                                msg: Box::new(msg.clone()),
                            });
                            close_menu = true;
                        }
                    });
            });

        // Clicking outside menu closes it immediately (skip the frame it just opened)
        if self.msg_menu_just_opened {
            self.msg_menu_just_opened = false;
        } else if let Some(ptr) = ctx.input(|i| {
            if i.pointer.primary_clicked() {
                i.pointer.interact_pos()
            } else {
                None
            }
        }) {
            if !area_resp.response.rect.contains(ptr) {
                close_menu = true;
            }
        }
        if close_menu {
            self.msg_menu = None;
        }
    }

    fn render_ecard_card(
        &mut self,
        ui: &mut egui::Ui,
        msg: &MessageRecord,
        text_color: Color32,
    ) {
        let p = self.palette;
        let is_birthday = msg.msg_type.contains("birthday")
            || msg.content.contains('🎂')
            || msg.content.to_lowercase().contains("sinh nhật");
        let is_reminder = msg.msg_type == "chat.reminder" || msg.content.contains('⏰');

        let card_accent = if is_birthday {
            Color32::from_rgb(236, 72, 153)
        } else if is_reminder {
            Color32::from_rgb(245, 158, 11)
        } else {
            p.accent
        };
        let card_bg = if msg.is_self {
            Color32::from_black_alpha(34)
        } else if p.dark {
            Color32::from_rgb(
                p.surface_bg.r().saturating_add(8),
                p.surface_bg.g().saturating_add(6),
                p.surface_bg.b().saturating_add(12),
            )
        } else {
            Color32::from_rgb(255, 250, 245)
        };
        let title_col = if msg.is_self {
            Color32::WHITE
        } else {
            p.text_primary
        };
        let body_col = if msg.is_self {
            Color32::from_rgba_unmultiplied(255, 255, 255, 230)
        } else {
            text_color
        };

        Frame::new()
            .fill(card_bg)
            .stroke(Stroke::new(1.2_f32, card_accent.gamma_multiply(0.55)))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::symmetric(10, 8))
            .show(ui, |ui| {
                ui.set_min_width(210.0);
                // Optional lazy-loaded ecard / birthday graphic thumbnail
                if let Some(ref th) = msg.thumb_hash {
                    if let Some(tex) = self.textures.get(th) {
                        let disp = fit_size(tex.size_vec2(), Vec2::new(250.0, 140.0));
                        let (img_r, _) = ui.allocate_exact_size(disp, Sense::hover());
                        ui.painter().image(
                            tex.id(),
                            img_r,
                            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                            Color32::WHITE,
                        );
                        ui.add_space(6.0);
                    } else if self.textures.mark_requested(th) {
                        let _ = self
                            .worker
                            .cmd_tx
                            .send(UiCommand::RequestThumbnail(th.clone()));
                    }
                }

                let mut link_url: Option<String> = None;
                let lines: Vec<&str> = msg
                    .content
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .collect();

                if let Some((first, rest)) = lines.split_first() {
                    let badge_txt = if is_birthday {
                        "🎂 CHÚC MỪNG SINH NHẬT"
                    } else if is_reminder {
                        "⏰ NHẮC HẸN"
                    } else {
                        "🎁 THIỆP ZALO"
                    };
                    ui.label(
                        RichText::new(badge_txt)
                            .size(10.5)
                            .strong()
                            .color(if msg.is_self {
                                Color32::from_rgb(254, 240, 138)
                            } else {
                                card_accent
                            }),
                    );
                    ui.add_space(2.0);
                    ui.label(RichText::new(*first).size(14.0).strong().color(title_col));
                    for line in rest {
                        if line.starts_with("http://") || line.starts_with("https://") {
                            link_url = Some((*line).to_string());
                        } else {
                            ui.add_space(3.0);
                            self.render_bubble_text_with_quote(ui, line, msg.is_self, body_col);
                        }
                    }
                } else {
                    ui.label(RichText::new("🎁 [Thiệp chúc mừng]").color(title_col));
                }

                if link_url.is_none() {
                    if let Some(ref u) = msg.media_url {
                        let low = u.to_ascii_lowercase();
                        let is_img = low.ends_with(".jpg")
                            || low.ends_with(".jpeg")
                            || low.ends_with(".png")
                            || low.ends_with(".webp")
                            || low.ends_with(".gif");
                        if u.starts_with("http") && !is_img {
                            link_url = Some(u.clone());
                        }
                    }
                }
                if let Some(url) = link_url {
                    ui.add_space(6.0);
                    if ui
                        .add(
                            Button::new(
                                RichText::new("🔗 Mở chi tiết thiệp")
                                    .small()
                                    .strong()
                                    .color(Color32::WHITE),
                            )
                            .fill(card_accent)
                            .corner_radius(CornerRadius::same(7)),
                        )
                        .clicked()
                    {
                        ui.ctx().open_url(OpenUrl::new_tab(url));
                    }
                }
            });
    }

    fn render_poll_card(
        &mut self,
        ui: &mut egui::Ui,
        msg: &MessageRecord,
        text_color: Color32,
        actions: &mut BubbleActions,
    ) {
        let p = self.palette;
        let poll_id = msg
            .media_url
            .as_deref()
            .and_then(|u| u.strip_prefix("poll://"))
            .and_then(|s| s.parse::<i64>().ok());

        if let Some(pid) = poll_id {
            if !self.polls.contains_key(&pid) && self.poll_requested.insert(pid) {
                let _ = self.worker.cmd_tx.send(UiCommand::LoadPollDetail(pid));
            }
        }

        let poll_info = poll_id.and_then(|pid| self.polls.get(&pid).cloned());
        Frame::new()
            .fill(if p.dark {
                Color32::from_rgb(24, 34, 48)
            } else {
                Color32::from_rgb(248, 250, 252)
            })
            .stroke(Stroke::new(1.0_f32, p.accent.gamma_multiply(0.45)))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::same(10))
            .show(ui, |ui| {
                ui.set_min_width(240.0);
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("📊 Bình chọn nhóm")
                            .small()
                            .strong()
                            .color(p.accent),
                    );
                    if let Some(ref info) = poll_info {
                        let status_lbl = if info.is_closed {
                            "Đã đóng"
                        } else {
                            "Đang mở"
                        };
                        let status_col = if info.is_closed {
                            p.text_muted
                        } else {
                            p.online_green
                        };
                        ui.label(RichText::new(format!("• {status_lbl}")).small().color(status_col));
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if let Some(pid) = poll_id {
                            if ui
                                .small_button("↻")
                                .on_hover_text("Tải lại kết quả bình chọn")
                                .clicked()
                            {
                                actions.refresh_poll_id = Some(pid);
                            }
                        }
                    });
                });
                ui.add_space(4.0);

                if let Some(info) = poll_info {
                    ui.label(
                        RichText::new(&info.question)
                            .strong()
                            .color(p.text_primary),
                    );
                    ui.add_space(6.0);

                    let total = info.total_votes.max(1) as f32;
                    for opt in &info.options {
                        let frac = (opt.votes.max(0) as f32 / total).clamp(0.0, 1.0);
                        Frame::new()
                            .fill(if opt.voted {
                                p.accent.gamma_multiply(0.16)
                            } else {
                                p.surface_bg
                            })
                            .stroke(Stroke::new(
                                1.0_f32,
                                if opt.voted { p.accent } else { p.border },
                            ))
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(Margin::symmetric(8, 6))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.vertical(|ui| {
                                        ui.label(
                                            RichText::new(&opt.content)
                                                .size(13.0)
                                                .color(p.text_primary),
                                        );
                                        let bar_w = 160.0_f32;
                                        let (bar_rect, _) = ui.allocate_exact_size(
                                            Vec2::new(bar_w, 6.0),
                                            Sense::hover(),
                                        );
                                        ui.painter().rect_filled(
                                            bar_rect,
                                            CornerRadius::same(3),
                                            p.border,
                                        );
                                        if frac > 0.0 {
                                            let fill_rect = Rect::from_min_size(
                                                bar_rect.min,
                                                Vec2::new((bar_w * frac).max(6.0), 6.0),
                                            );
                                            ui.painter().rect_filled(
                                                fill_rect,
                                                CornerRadius::same(3),
                                                p.accent,
                                            );
                                        }
                                    });
                                    ui.with_layout(
                                        Layout::right_to_left(Align::Center),
                                        |ui| {
                                            if !info.is_closed {
                                                let btn_lbl = if opt.voted {
                                                    "✓ Đã chọn"
                                                } else {
                                                    "Chọn"
                                                };
                                                let btn = Button::new(
                                                    RichText::new(btn_lbl).small().color(
                                                        if opt.voted {
                                                            Color32::WHITE
                                                        } else {
                                                            p.text_primary
                                                        },
                                                    ),
                                                )
                                                .fill(if opt.voted {
                                                    p.accent
                                                } else {
                                                    p.input_bg
                                                })
                                                .corner_radius(CornerRadius::same(6));
                                                if ui.add(btn).clicked() {
                                                    let mut next_ids: Vec<i64> = if info.allow_multi_choices {
                                                        info.options
                                                            .iter()
                                                            .filter(|o| o.voted)
                                                            .map(|o| o.option_id)
                                                            .collect()
                                                    } else {
                                                        Vec::new()
                                                    };
                                                    if opt.voted {
                                                        next_ids.retain(|id| *id != opt.option_id);
                                                    } else if !next_ids.contains(&opt.option_id) {
                                                        next_ids.push(opt.option_id);
                                                    }
                                                    actions.vote_poll_req =
                                                        Some((info.poll_id, next_ids));
                                                }
                                            }
                                            ui.label(
                                                RichText::new(format!("{} phiếu", opt.votes))
                                                    .small()
                                                    .color(p.text_muted),
                                            );
                                        },
                                    );
                                });
                            });
                        ui.add_space(4.0);
                    }
                    ui.label(
                        RichText::new(format!("Tổng cộng: {} lượt bình chọn", info.total_votes))
                            .small()
                            .color(p.text_muted),
                    );
                } else {
                    ui.label(RichText::new(&msg.content).color(text_color));
                    if poll_id.is_some() {
                        ui.label(
                            RichText::new("Đang tải chi tiết bình chọn...")
                                .small()
                                .color(p.text_muted),
                        );
                    }
                }
            });
    }

    fn render_bubble_text_with_quote(
        &mut self,
        ui: &mut egui::Ui,
        raw_content: &str,
        is_self: bool,
        text_color: Color32,
    ) {
        let p = self.palette;
        let formatted = theme::format_zalo_emoticons(raw_content);
        if let Some((q_sender, q_text, body)) = split_quote_header(&formatted) {
            let quote_bg = if p.dark {
                if is_self {
                    Color32::from_rgb(0, 82, 204)
                } else {
                    Color32::from_rgb(40, 50, 66)
                }
            } else if is_self {
                Color32::from_rgb(198, 223, 255)
            } else {
                Color32::from_rgb(241, 245, 249)
            };
            let bar_color = if is_self && p.dark {
                Color32::from_rgb(147, 197, 253)
            } else {
                p.accent
            };

            let q_resp = Frame::new()
                .fill(quote_bg)
                .corner_radius(CornerRadius::same(6))
                .inner_margin(Margin {
                    left: 11,
                    right: 10,
                    top: 6,
                    bottom: 6,
                })
                .show(ui, |ui| {
                    ui.vertical(|ui| {
                        ui.add(
                            egui::Label::new(
                                RichText::new(q_sender)
                                    .size(12.0)
                                    .strong()
                                    .color(if is_self && p.dark {
                                        Color32::WHITE
                                    } else {
                                        p.text_primary
                                    }),
                            )
                            .wrap(),
                        );
                        ui.add(
                            egui::Label::new(
                                RichText::new(truncate_chars(q_text, 120))
                                    .size(12.0)
                                    .color(if is_self && p.dark {
                                        Color32::from_white_alpha(200)
                                    } else {
                                        p.text_secondary
                                    }),
                            )
                            .wrap(),
                        );
                    });
                });

            let qrect = q_resp.response.rect;
            let bar_rect = Rect::from_min_max(
                Pos2::new(qrect.min.x + 2.0, qrect.min.y + 4.0),
                Pos2::new(qrect.min.x + 5.0, qrect.max.y - 4.0),
            );
            ui.painter()
                .rect_filled(bar_rect, CornerRadius::same(2), bar_color);

            ui.add_space(6.0);
            self.render_text_with_links_and_emojis(ui, body, text_color, bar_color);
        } else {
            let link_col = if is_self && p.dark {
                Color32::from_rgb(191, 219, 254)
            } else {
                p.accent
            };
            self.render_text_with_links_and_emojis(ui, &formatted, text_color, link_col);
        }
    }

    fn render_text_with_links_and_emojis(
        &mut self,
        ui: &mut egui::Ui,
        text: &str,
        text_color: Color32,
        link_color: Color32,
    ) {
        let has_urls = !extract_urls(text).is_empty();
        let has_mentions = text.contains('@');
        let has_emojis = emoji::split_text_and_emojis(text)
            .iter()
            .any(|s| matches!(s, TextSegment::Emoji { .. }));

        if !has_urls && !has_emojis && !has_mentions {
            ui.add(
                egui::Label::new(RichText::new(text).color(text_color))
                    .wrap()
                    .selectable(true),
            );
            return;
        }

        // Build lightweight lookup list ONLY when text actually contains `@`
        let known_contacts: Vec<(String, String, String)> = if has_mentions {
            let pool: &[ThreadRecord] = if !self.contacts.is_empty() {
                &self.contacts
            } else {
                &self.threads
            };
            let mut list: Vec<(String, String, String)> = pool
                .iter()
                .filter(|t| !t.is_group && !t.name.trim().is_empty())
                .map(|t| (t.id.clone(), t.name.clone(), fold_vietnamese(&t.name)))
                .collect();
            // Include own profile name too
            let own_n = self.friendly_own_name().to_string();
            if !own_n.is_empty() {
                list.push((self.uid.clone(), own_n.clone(), fold_vietnamese(&own_n)));
            }
            // Longest name first so `@Nguyễn Văn An` matches before `@Nguyễn`
            list.sort_by_key(|a| std::cmp::Reverse(a.2.len()));
            list
        } else {
            Vec::new()
        };

        for line in text.lines() {
            let segs = emoji::split_text_and_emojis(line);
            let line_has_urls = !extract_urls(line).is_empty();
            let line_has_mentions = line.contains('@');
            let line_has_emojis = segs
                .iter()
                .any(|s| matches!(s, TextSegment::Emoji { .. }));
            if !line_has_urls && !line_has_emojis && !line_has_mentions {
                ui.add(
                    egui::Label::new(RichText::new(line).color(text_color))
                        .wrap()
                        .selectable(true),
                );
                continue;
            }
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                for seg in segs {
                    match seg {
                        TextSegment::Emoji { raw, codepoint } => {
                            self.ensure_emoji_requested(&codepoint);
                            if let Some(tex) = self.emoji_textures.get(&codepoint) {
                                ui.image((tex.id(), Vec2::splat(18.0)));
                            } else {
                                ui.label(RichText::new(raw).color(text_color));
                            }
                        }
                        TextSegment::Text(chunk) => {
                            let parts = if chunk.contains('@') {
                                split_text_and_mentions(chunk, &known_contacts)
                            } else {
                                vec![MentionPiece::Plain(chunk.to_string())]
                            };
                            for part in parts {
                                match part {
                                    MentionPiece::Mention {
                                        display,
                                        target_id,
                                        is_all,
                                    } => {
                                        let hover_tip = if is_all {
                                            "Nhắc tên tất cả thành viên trong nhóm".to_string()
                                        } else if target_id.is_some() {
                                            format!("Bấm để mở trò chuyện 1-1 với {}", display.trim_start_matches('@'))
                                        } else {
                                            format!("Bấm để tìm '{}' trong Danh bạ", display.trim_start_matches('@'))
                                        };
                                        let resp = ui
                                            .add(
                                                egui::Label::new(
                                                    RichText::new(&display)
                                                        .strong()
                                                        .color(link_color),
                                                )
                                                .sense(Sense::click()),
                                            )
                                            .on_hover_cursor(if is_all {
                                                CursorIcon::Default
                                            } else {
                                                CursorIcon::PointingHand
                                            })
                                            .on_hover_text(hover_tip);
                                        if resp.hovered() && !is_all {
                                            let y = resp.rect.max.y;
                                            ui.painter().line_segment(
                                                [Pos2::new(resp.rect.min.x, y), Pos2::new(resp.rect.max.x, y)],
                                                Stroke::new(1.2_f32, link_color),
                                            );
                                        }
                                        if resp.clicked() && !is_all {
                                            if let Some(uid) = target_id {
                                                if uid != self.uid {
                                                    self.pending_jump_thread = Some(uid);
                                                }
                                            } else {
                                                self.pending_open_contact_search = Some(
                                                    display.trim_start_matches('@').trim().to_string(),
                                                );
                                            }
                                        }
                                    }
                                    MentionPiece::Plain(plain) => {
                                        if extract_urls(&plain).is_empty() {
                                            let t = plain.trim();
                                            if !t.is_empty() {
                                                ui.label(RichText::new(t).color(text_color));
                                            }
                                        } else {
                                            for token in plain.split_whitespace() {
                                                if let Some(clean) = clean_http_url(token) {
                                                    if ui
                                                        .link(
                                                            RichText::new(token)
                                                                .color(link_color)
                                                                .underline(),
                                                        )
                                                        .on_hover_text(&clean)
                                                        .clicked()
                                                    {
                                                        ui.ctx().open_url(OpenUrl::new_tab(clean));
                                                    }
                                                } else {
                                                    ui.label(RichText::new(token).color(text_color));
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            });
        }
    }

    fn render_create_poll_modal(&mut self, ctx: &egui::Context) {
        if !self.show_create_poll {
            return;
        }
        let Some(group_id) = self.selected_thread.clone() else {
            self.show_create_poll = false;
            return;
        };
        let p = self.palette;
        let mut close_it = false;
        let mut submit = false;

        egui::Window::new("Tạo bình chọn nhóm")
            .collapsible(false)
            .resizable(false)
            .fixed_size(Vec2::new(400.0, 380.0))
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(RichText::new("Câu hỏi bình chọn:").strong());
                ui.add(
                    TextEdit::singleline(&mut self.poll_question)
                        .desired_width(ui.available_width())
                        .hint_text("Ví dụ: Trưa nay nhóm mình ăn gì?"),
                );
                ui.add_space(8.0);
                ui.label(RichText::new("Các phương án lựa chọn:").strong());

                let mut remove_idx: Option<usize> = None;
                egui::ScrollArea::vertical()
                    .max_height(180.0)
                    .show(ui, |ui| {
                        let len = self.poll_options.len();
                        for (idx, opt) in self.poll_options.iter_mut().enumerate() {
                            ui.horizontal(|ui| {
                                ui.add(
                                    TextEdit::singleline(opt)
                                        .desired_width((ui.available_width() - 34.0).max(160.0))
                                        .hint_text(format!("Phương án {}", idx + 1)),
                                );
                                if len > 2 && ui.small_button("✕").clicked() {
                                    remove_idx = Some(idx);
                                }
                            });
                        }
                    });
                if let Some(i) = remove_idx {
                    self.poll_options.remove(i);
                }

                if self.poll_options.len() < 10 && ui.button("+ Thêm phương án").clicked() {
                    self.poll_options.push(String::new());
                }
                ui.add_space(6.0);
                ui.checkbox(
                    &mut self.poll_allow_multi,
                    "Cho phép chọn nhiều phương án cùng lúc",
                );
                ui.separator();

                let valid_options: Vec<String> = self
                    .poll_options
                    .iter()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                let can_create = !self.poll_question.trim().is_empty() && valid_options.len() >= 2;

                ui.horizontal(|ui| {
                    let create_btn = Button::new(
                        RichText::new("Tạo bình chọn")
                            .color(Color32::WHITE)
                            .strong(),
                    )
                    .fill(if can_create { p.accent } else { p.text_muted });
                    if ui.add_enabled(can_create, create_btn).clicked() {
                        submit = true;
                    }
                    if ui.button("Hủy").clicked() {
                        close_it = true;
                    }
                });
            });

        if submit {
            let options: Vec<String> = self
                .poll_options
                .iter()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            let _ = self.worker.cmd_tx.send(UiCommand::CreatePoll {
                group_id,
                question: self.poll_question.trim().to_string(),
                options,
                allow_multi: self.poll_allow_multi,
            });
            close_it = true;
        }
        if close_it {
            self.show_create_poll = false;
        }
    }

    fn filter_pill(&mut self, ui: &mut egui::Ui, target: ThreadFilter, label: &str, p: &Palette) {
        let active = self.filter == target;
        let fill = if active { p.accent } else { p.input_bg };
        let fg = if active {
            Color32::WHITE
        } else {
            p.text_secondary
        };
        let btn = Button::new(RichText::new(label).size(12.5).color(fg))
            .fill(fill)
            .stroke(Stroke::NONE)
            .corner_radius(CornerRadius::same(14));
        if ui.add(btn).clicked() {
            self.filter = target;
        }
    }

    fn render_lightbox(&mut self, ctx: &egui::Context) {
        if self.lightbox.is_none() {
            return;
        }

        // Keyboard left/right navigation inside Lightbox
        if ctx.input(|i| i.key_pressed(Key::ArrowLeft)) {
            self.navigate_lightbox(-1);
        } else if ctx.input(|i| i.key_pressed(Key::ArrowRight)) {
            self.navigate_lightbox(1);
        }

        let p = self.palette;
        let mut close_it = false;
        let mut nav_delta: isize = 0;
        let mut save_req: Option<(Option<String>, Option<String>, String)> = None;
        let mut open_os_req: Option<(Option<String>, Option<String>, String)> = None;
        let mut copy_status: Option<String> = None;
        let screen = ctx.screen_rect().size();
        let win_w = (screen.x * 0.78).clamp(520.0, 960.0);
        let win_h = (screen.y * 0.80).clamp(420.0, 720.0);

        if let Some(ref mut lb) = self.lightbox {
            let wheel_y = ctx.input(|i| {
                if i.modifiers.command {
                    i.smooth_scroll_delta.y
                } else {
                    0.0
                }
            });
            if wheel_y.abs() > 1.0 {
                lb.zoom = (lb.zoom + wheel_y * 0.0025).clamp(0.5, 3.0);
            }

            let cur_title = lb
                .current()
                .map(|c| c.title.clone())
                .unwrap_or_else(|| "image.jpg".into());
            let total = lb.gallery.len();
            let pos = lb.index + 1;

            egui::Window::new(format!("Xem ảnh ({pos}/{total}) — {cur_title}"))
                .collapsible(false)
                .resizable(true)
                .fixed_size(Vec2::new(win_w, win_h))
                .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        if total > 1 {
                            if ui.button("◀ Trước").clicked() {
                                nav_delta = -1;
                            }
                            if ui.button("Sau ▶").clicked() {
                                nav_delta = 1;
                            }
                            ui.separator();
                        }
                        if ui.button("-").clicked() {
                            lb.zoom = (lb.zoom - 0.25).max(0.5);
                        }
                        if ui.button(format!("{:.0}%", lb.zoom * 100.0)).clicked() {
                            lb.zoom = 1.0;
                        }
                        if ui.button("+").clicked() {
                            lb.zoom = (lb.zoom + 0.25).min(3.0);
                        }
                        ui.separator();

                        if let Some((w, h, ref rgba)) = lb.raw_rgba {
                            if ui.button("Sao chép ảnh").clicked() {
                                if let Ok(mut cb) = arboard::Clipboard::new() {
                                    let data = arboard::ImageData {
                                        width: w as usize,
                                        height: h as usize,
                                        bytes: std::borrow::Cow::Borrowed(rgba),
                                    };
                                    if cb.set_image(data).is_ok() {
                                        copy_status = Some("Đã sao chép ảnh vào Clipboard!".into());
                                    }
                                }
                            }
                        }

                        if let Some(cur) = lb.current() {
                            if ui.button("Mở bằng ứng dụng ảnh").clicked() {
                                open_os_req = Some((
                                    cur.media_hash.clone(),
                                    cur.fallback_url.clone(),
                                    cur.title.clone(),
                                ));
                            }
                            let save_btn = Button::new(
                                RichText::new("Lưu ảnh...")
                                    .color(Color32::WHITE)
                                    .strong(),
                            )
                            .fill(p.accent);
                            if ui.add(save_btn).clicked() {
                                save_req = Some((
                                    cur.media_hash.clone(),
                                    cur.fallback_url.clone(),
                                    cur.title.clone(),
                                ));
                            }
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.button("Đóng (Esc)").clicked() {
                                close_it = true;
                            }
                        });
                    });
                    ui.separator();

                    let view_w = (win_w - 36.0).max(260.0);
                    let view_h = (win_h - 86.0).max(240.0);
                    if let Some(ref tex) = lb.texture {
                        let base = fit_size(tex.size_vec2(), Vec2::new(view_w, view_h));
                        let disp = base * lb.zoom;
                        egui::ScrollArea::both()
                            .max_width(view_w)
                            .max_height(view_h)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                ui.vertical_centered(|ui| {
                                    ui.image((tex.id(), disp));
                                });
                            });
                    } else {
                        ui.allocate_ui(Vec2::new(view_w, view_h), |ui| {
                            ui.centered_and_justified(|ui| {
                                ui.label("Đang tải ảnh độ phân giải gốc...");
                            });
                        });
                    }
                });
        }

        if let Some(msg) = copy_status {
            self.status_banner = msg;
        }
        if nav_delta != 0 {
            self.navigate_lightbox(nav_delta);
        }
        if close_it {
            self.lightbox = None;
        }
        if let Some((media_hash, fallback_url, filename)) = open_os_req {
            let _ = self.worker.cmd_tx.send(UiCommand::OpenAttachment {
                media_hash,
                fallback_url,
                filename,
            });
        }
        if let Some((media_hash, fallback_url, suggested)) = save_req {
            if let Some(dest) = rfd::FileDialog::new()
                .set_file_name(&suggested)
                .save_file()
            {
                let _ = self.worker.cmd_tx.send(UiCommand::SaveAttachmentToPath {
                    media_hash,
                    fallback_url,
                    dest_path: dest,
                });
            }
        }
    }

    fn render_forward_modal(&mut self, ctx: &egui::Context) {
        let Some(msg_to_fwd) = self.forward_modal_msg.clone() else {
            return;
        };
        let p = self.palette;
        let mut close_it = false;
        let mut chosen: Option<(String, bool)> = None;

        egui::Window::new("Chuyển tiếp tin nhắn")
            .collapsible(false)
            .resizable(false)
            .fixed_size(Vec2::new(380.0, 440.0))
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(format!(
                        "Nội dung: {}",
                        truncate_chars(&msg_to_fwd.content, 60)
                    ))
                    .small()
                    .color(p.text_secondary),
                );
                ui.add_space(6.0);
                ui.add(
                    TextEdit::singleline(&mut self.forward_search)
                        .desired_width(ui.available_width())
                        .hint_text("Tìm bạn bè hoặc nhóm để chuyển tiếp..."),
                );
                ui.add_space(6.0);
                ui.separator();

                let fq = fold_vietnamese(self.forward_search.trim());
                egui::ScrollArea::vertical()
                    .max_height(310.0)
                    .show(ui, |ui| {
                        for t in &self.threads {
                            if !fq.is_empty() && !fold_vietnamese(&t.name).contains(&fq) {
                                continue;
                            }
                            let prefix = if t.is_group { "[Nhóm] " } else { "" };
                            if ui
                                .selectable_label(false, format!("{prefix}{}", t.name))
                                .clicked()
                            {
                                chosen = Some((t.id.clone(), t.is_group));
                            }
                        }
                    });
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("Hủy").clicked() {
                        close_it = true;
                    }
                });
            });

        if let Some((target_thread_id, target_is_group)) = chosen {
            let _ = self.worker.cmd_tx.send(UiCommand::ForwardMessage {
                target_thread_id,
                target_is_group,
                msg: Box::new(msg_to_fwd),
            });
            close_it = true;
        }
        if close_it {
            self.forward_modal_msg = None;
            self.forward_search.clear();
        }
    }

    fn render_vault_settings_view(&mut self, ctx: &egui::Context) {
        let p = self.palette;
        let canvas = Frame::new().fill(p.chat_bg);
        egui::CentralPanel::default().frame(canvas).show(ctx, |ui| {
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        ui.set_max_width(760.0);
                        ui.add_space(18.0);
                        ui.with_layout(Layout::top_down(Align::LEFT), |ui| {
                            ui.label(
                                RichText::new("Kho lưu trữ E2EE & Cài đặt")
                                    .size(20.0)
                                    .strong()
                                    .color(p.text_primary),
                            );
                            ui.label(
                                RichText::new(
                                    "Phiên đăng nhập & khóa S3 luôn được mã hóa bằng Windows DPAPI. Cấu hình lưu tại config.toml.",
                                )
                                .small()
                                .color(p.text_muted),
                            );
                            ui.add_space(10.0);

                            // Segmented Settings Category Tabs
                            Frame::new()
                                .fill(p.surface_bg)
                                .stroke(Stroke::new(1.0_f32, p.border))
                                .corner_radius(CornerRadius::same(10))
                                .inner_margin(Margin::same(6))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal_wrapped(|ui| {
                                        for (tab_id, label) in [
                                            (SettingsTab::Appearance, "🎨 Giao diện & Ứng dụng"),
                                            (SettingsTab::CloudVault, "☁ Kho E2EE & Đám mây"),
                                            (SettingsTab::PhoneSync, "📱 Đồng bộ Điện thoại"),
                                            (SettingsTab::Updates, "⬆ Cập nhật & Hệ thống"),
                                        ] {
                                            let active = self.settings_tab == tab_id;
                                            let btn = Button::new(
                                                RichText::new(label).size(13.0).color(if active {
                                                    Color32::WHITE
                                                } else {
                                                    p.text_primary
                                                }),
                                            )
                                            .fill(if active {
                                                p.accent
                                            } else {
                                                Color32::TRANSPARENT
                                            })
                                            .corner_radius(CornerRadius::same(8))
                                            .min_size(Vec2::new(150.0, 32.0));
                                            if ui.add(btn).clicked() {
                                                self.settings_tab = tab_id;
                                            }
                                        }
                                    });
                                });
                            ui.add_space(12.0);

                            match self.settings_tab {
                                SettingsTab::Appearance => {
                                    settings_card(
                                        ui,
                                        &p,
                                        "Bảng màu dịu mắt & Đọc sách (giảm gam sáng chói)",
                                        |ui| {
                                            let active_preset = self.current_theme_preset();
                                            let cell_w = ((ui.available_width() - 20.0) / 3.0)
                                                .clamp(170.0, 232.0);
                                            egui::Grid::new("settings_theme_grid")
                                                .num_columns(3)
                                                .spacing(Vec2::new(8.0, 8.0))
                                                .show(ui, |ui| {
                                                    for (idx, &preset) in
                                                        ThemePreset::ALL.iter().enumerate()
                                                    {
                                                        let selected = active_preset == preset;
                                                        let (bg_sw, acc_sw) = preset.swatches();
                                                        let pill_fill = if selected {
                                                            p.accent
                                                        } else {
                                                            p.input_bg
                                                        };
                                                        let text_col = if selected {
                                                            Color32::WHITE
                                                        } else {
                                                            p.text_primary
                                                        };
                                                        let frame_resp = Frame::new()
                                                            .fill(pill_fill)
                                                            .stroke(Stroke::new(
                                                                1.0_f32,
                                                                if selected {
                                                                    p.accent
                                                                } else {
                                                                    p.border
                                                                },
                                                            ))
                                                            .corner_radius(CornerRadius::same(8))
                                                            .inner_margin(Margin::symmetric(10, 7))
                                                            .show(ui, |ui| {
                                                                ui.set_min_width(cell_w - 22.0);
                                                                ui.horizontal(|ui| {
                                                                    ui.spacing_mut().item_spacing.x = 6.0;
                                                                    let (sw_rect, _) = ui
                                                                        .allocate_exact_size(
                                                                            Vec2::new(18.0, 14.0),
                                                                            Sense::hover(),
                                                                        );
                                                                    let pt = ui.painter();
                                                                    pt.circle_filled(
                                                                        Pos2::new(
                                                                            sw_rect.min.x + 5.5,
                                                                            sw_rect.center().y,
                                                                        ),
                                                                        5.5,
                                                                        bg_sw,
                                                                    );
                                                                    pt.circle_stroke(
                                                                        Pos2::new(
                                                                            sw_rect.min.x + 5.5,
                                                                            sw_rect.center().y,
                                                                        ),
                                                                        5.5,
                                                                        Stroke::new(
                                                                            1.0_f32,
                                                                            Color32::from_black_alpha(
                                                                                65,
                                                                            ),
                                                                        ),
                                                                    );
                                                                    pt.circle_filled(
                                                                        Pos2::new(
                                                                            sw_rect.min.x + 12.5,
                                                                            sw_rect.center().y,
                                                                        ),
                                                                        5.0,
                                                                        acc_sw,
                                                                    );
                                                                    ui.label(
                                                                        RichText::new(preset.label())
                                                                            .size(12.5)
                                                                            .color(text_col),
                                                                    );
                                                                });
                                                            });
                                                        let pill_resp = ui
                                                            .interact(
                                                                frame_resp.response.rect,
                                                                Id::new(("theme_pill", preset.id())),
                                                                Sense::click(),
                                                            )
                                                            .on_hover_cursor(
                                                                CursorIcon::PointingHand,
                                                            );
                                                        if pill_resp.clicked() {
                                                            self.set_theme_preset(ctx, preset);
                                                        }
                                                        if (idx + 1).is_multiple_of(3) {
                                                            ui.end_row();
                                                        }
                                                    }
                                                });

                                            ui.add_space(10.0);
                                            ui.label(
                                                RichText::new("Màu nhấn cá nhân (nút bấm, huy hiệu BT & bong bóng tin bạn gửi):")
                                                    .strong(),
                                            );
                                            ui.add_space(4.0);
                                            let cur_accent = AccentChoice::from_id(
                                                &self.config.desktop.accent_override,
                                            );
                                            ui.horizontal_wrapped(|ui| {
                                                for ac in AccentChoice::ALL {
                                                    let active = cur_accent == *ac;
                                                    let sw_col = ac.color().unwrap_or(p.accent);
                                                    let fill = if active {
                                                        sw_col
                                                    } else {
                                                        p.input_bg
                                                    };
                                                    let txt_col = if active {
                                                        Color32::WHITE
                                                    } else {
                                                        p.text_primary
                                                    };
                                                    let fr = Frame::new()
                                                        .fill(fill)
                                                        .stroke(Stroke::new(
                                                            if active { 1.5_f32 } else { 1.0_f32 },
                                                            if active { sw_col } else { p.border },
                                                        ))
                                                        .corner_radius(CornerRadius::same(16))
                                                        .inner_margin(Margin::symmetric(10, 5))
                                                        .show(ui, |ui| {
                                                            ui.horizontal(|ui| {
                                                                ui.spacing_mut().item_spacing.x = 5.0;
                                                                let (sr, _) = ui.allocate_exact_size(
                                                                    Vec2::splat(11.0),
                                                                    Sense::hover(),
                                                                );
                                                                ui.painter().circle_filled(
                                                                    sr.center(),
                                                                    5.0,
                                                                    if active { Color32::WHITE } else { sw_col },
                                                                );
                                                                ui.label(
                                                                    RichText::new(ac.label())
                                                                        .size(12.0)
                                                                        .color(txt_col),
                                                                );
                                                            });
                                                        });
                                                    let resp = ui
                                                        .interact(
                                                            fr.response.rect,
                                                            Id::new(("accent_pill", ac.id())),
                                                            Sense::click(),
                                                        )
                                                        .on_hover_cursor(CursorIcon::PointingHand);
                                                    if resp.clicked() {
                                                        self.config.desktop.accent_override =
                                                            ac.id().to_string();
                                                        self.ensure_theme(ctx);
                                                    }
                                                }
                                            });

                                            ui.add_space(10.0);
                                            ui.horizontal(|ui| {
                                                ui.label("Chữ ký / Khẩu hiệu cá nhân:");
                                                ui.add(
                                                    TextEdit::singleline(
                                                        &mut self.config.desktop.personal_tagline,
                                                    )
                                                    .desired_width(340.0)
                                                    .hint_text("ZaloBT • Bản cá nhân siêu nhẹ & riêng tư"),
                                                );
                                            });

                                            ui.add_space(10.0);
                                            ui.horizontal(|ui| {
                                                ui.label("Cỡ chữ hiển thị:");
                                                for (label, scale) in [
                                                    ("Nhỏ (90%)", 0.90_f32),
                                                    ("Vừa (100%)", 1.00_f32),
                                                    ("Lớn (115%)", 1.15_f32),
                                                ] {
                                                    let active = (self.config.desktop.font_scale
                                                        - scale)
                                                        .abs()
                                                        < 0.03;
                                                    let btn = Button::new(RichText::new(label).color(
                                                        if active {
                                                            Color32::WHITE
                                                        } else {
                                                            p.text_primary
                                                        },
                                                    ))
                                                    .fill(if active { p.accent } else { p.input_bg });
                                                    if ui.add(btn).clicked() {
                                                        self.config.desktop.font_scale = scale;
                                                        self.ensure_theme(ctx);
                                                    }
                                                }
                                            });
                                        },
                                    );

                                    ui.add_space(10.0);

                                    settings_card(
                                        ui,
                                        &p,
                                        "🖼 Ảnh nền mờ nhẹ (Dashboard & Cửa sổ Chat — Tự động nén WebP)",
                                        |ui| {
                                            self.render_wallpaper_controls(ui, ctx, false);
                                        },
                                    );

                                    ui.add_space(10.0);

                                    settings_card(
                                        ui,
                                        &p,
                                        "Khởi động, Mật độ hiển thị, System Tray & Giới hạn ổ đĩa",
                                        |ui| {
                                            ui.checkbox(
                                                &mut self.config.desktop.start_on_dashboard,
                                                "Mở thẳng Dashboard cá nhân khi khởi động ứng dụng",
                                            );
                                            ui.checkbox(
                                                &mut self.config.desktop.compact_mode,
                                                "Chế độ mật độ Gọn (Compact) — hiển thị nhiều hội thoại hơn",
                                            );
                                            ui.checkbox(
                                                &mut self.config.desktop.close_to_tray,
                                                "Bấm nút X sẽ thu gọn xuống System Tray (chạy nền nhẹ RAM)",
                                            );
                                            ui.checkbox(
                                                &mut self.config.desktop.enable_toast,
                                                "Bật Windows Toast Notification khi có tin nhắn mới",
                                            );
                                            ui.checkbox(
                                                &mut self.config.desktop.toast_hide_preview,
                                                "Ẩn nội dung tin nhắn trên thông báo Toast (riêng tư)",
                                            );
                                            ui.checkbox(
                                                &mut self.config.cache.auto_download_images,
                                                "Tự động tải ảnh/tệp đến về LruMediaCache & tạo thumbnail WebP",
                                            );
                                            ui.add_space(4.0);
                                            ui.horizontal_wrapped(|ui| {
                                                ui.label("Trần cache cục bộ (MB):");
                                                ui.add(
                                                    egui::DragValue::new(
                                                        &mut self.config.cache.max_disk_mb,
                                                    )
                                                    .range(128..=32768)
                                                    .speed(64),
                                                );
                                                ui.label("  •  Giới hạn tự tải mỗi file (MB):");
                                                ui.add(
                                                    egui::DragValue::new(
                                                        &mut self.config.cache.auto_download_max_mb,
                                                    )
                                                    .range(1..=100),
                                                );
                                            });
                                        },
                                    );

                                    ui.add_space(10.0);

                                    // Quick Replies / Slash Commands management card
                                    settings_card(
                                        ui,
                                        &p,
                                        "⚡ Tin nhắn mẫu / Gõ tắt nhanh (gõ / đầu dòng trong ô chat)",
                                        |ui| {
                                            ui.label(
                                                RichText::new(
                                                    "Gõ / ở đầu ô soạn tin để mở bảng gợi ý nhanh (chọn bằng ↑↓ + Enter/Tab). Lưu gọn trong config.toml.",
                                                )
                                                .small()
                                                .color(p.text_muted),
                                            );
                                            ui.add_space(6.0);

                                            let mut delete_idx: Option<usize> = None;
                                            let mut start_edit_idx: Option<usize> = None;
                                            if self.config.desktop.quick_replies.is_empty() {
                                                ui.label(
                                                    RichText::new("Chưa có mẫu gõ tắt nào. Thêm mẫu đầu tiên bên dưới.")
                                                        .small()
                                                        .italics()
                                                        .color(p.text_muted),
                                                );
                                            } else {
                                                for (idx, qr) in self
                                                    .config
                                                    .desktop
                                                    .quick_replies
                                                    .iter()
                                                    .enumerate()
                                                {
                                                    Frame::new()
                                                        .fill(p.input_bg)
                                                        .stroke(Stroke::new(1.0_f32, p.border))
                                                        .corner_radius(CornerRadius::same(8))
                                                        .inner_margin(Margin::symmetric(10, 6))
                                                        .show(ui, |ui| {
                                                            ui.horizontal(|ui| {
                                                                Frame::new()
                                                                    .fill(p.accent)
                                                                    .corner_radius(
                                                                        CornerRadius::same(6),
                                                                    )
                                                                    .inner_margin(
                                                                        Margin::symmetric(6, 1),
                                                                    )
                                                                    .show(ui, |ui| {
                                                                        ui.label(
                                                                            RichText::new(format!(
                                                                                "/{}",
                                                                                qr.shortcut
                                                                            ))
                                                                            .small()
                                                                            .strong()
                                                                            .color(Color32::WHITE),
                                                                        );
                                                                    });
                                                                if !qr.title.trim().is_empty() {
                                                                    ui.label(
                                                                        RichText::new(&qr.title)
                                                                            .strong()
                                                                            .size(12.5),
                                                                    );
                                                                }
                                                                ui.with_layout(
                                                                    Layout::right_to_left(
                                                                        Align::Center,
                                                                    ),
                                                                    |ui| {
                                                                        if ui
                                                                            .small_button("🗑 Xóa")
                                                                            .clicked()
                                                                        {
                                                                            delete_idx = Some(idx);
                                                                        }
                                                                        if ui
                                                                            .small_button("✏ Sửa")
                                                                            .clicked()
                                                                        {
                                                                            start_edit_idx =
                                                                                Some(idx);
                                                                        }
                                                                    },
                                                                );
                                                            });
                                                            let preview: String = qr
                                                                .content
                                                                .chars()
                                                                .map(|c| {
                                                                    if c == '\n' || c == '\r' {
                                                                        ' '
                                                                    } else {
                                                                        c
                                                                    }
                                                                })
                                                                .take(100)
                                                                .collect();
                                                            ui.label(
                                                                RichText::new(preview)
                                                                    .small()
                                                                    .color(p.text_muted),
                                                            );
                                                        });
                                                    ui.add_space(4.0);
                                                }
                                            }

                                            if let Some(idx) = start_edit_idx {
                                                if let Some(qr) =
                                                    self.config.desktop.quick_replies.get(idx)
                                                {
                                                    self.qr_edit_idx = Some(idx);
                                                    self.qr_shortcut_input = qr.shortcut.clone();
                                                    self.qr_title_input = qr.title.clone();
                                                    self.qr_content_input = qr.content.clone();
                                                }
                                            }
                                            if let Some(idx) = delete_idx {
                                                if idx < self.config.desktop.quick_replies.len() {
                                                    self.config.desktop.quick_replies.remove(idx);
                                                    if self.qr_edit_idx == Some(idx) {
                                                        self.qr_edit_idx = None;
                                                        self.qr_shortcut_input.clear();
                                                        self.qr_title_input.clear();
                                                        self.qr_content_input.clear();
                                                    }
                                                    let _ = self.worker.cmd_tx.send(
                                                        UiCommand::SaveConfig(Box::new(
                                                            self.config.clone(),
                                                        )),
                                                    );
                                                }
                                            }

                                            ui.add_space(6.0);
                                            ui.separator();
                                            ui.add_space(4.0);
                                            ui.horizontal_wrapped(|ui| {
                                                ui.label("Phím tắt:");
                                                ui.add(
                                                    TextEdit::singleline(
                                                        &mut self.qr_shortcut_input,
                                                    )
                                                    .desired_width(110.0)
                                                    .hint_text("vd: stk, dc"),
                                                );
                                                ui.label("Tiêu đề:");
                                                ui.add(
                                                    TextEdit::singleline(&mut self.qr_title_input)
                                                        .desired_width(210.0)
                                                        .hint_text("vd: Số tài khoản"),
                                                );
                                            });
                                            ui.add_space(4.0);
                                            ui.add(
                                                TextEdit::multiline(&mut self.qr_content_input)
                                                    .desired_rows(2)
                                                    .desired_width(ui.available_width().min(560.0))
                                                    .hint_text(
                                                        "Nội dung đầy đủ sẽ được chèn vào ô soạn tin...",
                                                    ),
                                            );
                                            ui.add_space(4.0);
                                            ui.horizontal(|ui| {
                                                let clean_sc = self
                                                    .qr_shortcut_input
                                                    .trim()
                                                    .trim_start_matches('/')
                                                    .replace(char::is_whitespace, "")
                                                    .to_lowercase();
                                                let can_save_qr = !clean_sc.is_empty()
                                                    && !self.qr_content_input.trim().is_empty();
                                                let lbl = if self.qr_edit_idx.is_some() {
                                                    "💾 Cập nhật mẫu"
                                                } else {
                                                    "➕ Thêm mẫu gõ tắt"
                                                };
                                                let btn = Button::new(
                                                    RichText::new(lbl)
                                                        .color(Color32::WHITE)
                                                        .strong(),
                                                )
                                                .fill(if can_save_qr {
                                                    p.accent
                                                } else {
                                                    p.text_muted
                                                });
                                                if ui.add_enabled(can_save_qr, btn).clicked() {
                                                    let item = QuickReply {
                                                        shortcut: clean_sc,
                                                        title: self
                                                            .qr_title_input
                                                            .trim()
                                                            .to_string(),
                                                        content: self
                                                            .qr_content_input
                                                            .trim()
                                                            .to_string(),
                                                    };
                                                    if let Some(idx) = self.qr_edit_idx.take() {
                                                        if let Some(slot) = self
                                                            .config
                                                            .desktop
                                                            .quick_replies
                                                            .get_mut(idx)
                                                        {
                                                            *slot = item;
                                                        } else {
                                                            self.config
                                                                .desktop
                                                                .quick_replies
                                                                .push(item);
                                                        }
                                                    } else if let Some(slot) = self
                                                        .config
                                                        .desktop
                                                        .quick_replies
                                                        .iter_mut()
                                                        .find(|q| q.shortcut == item.shortcut)
                                                    {
                                                        *slot = item;
                                                    } else {
                                                        self.config
                                                            .desktop
                                                            .quick_replies
                                                            .push(item);
                                                    }
                                                    self.qr_shortcut_input.clear();
                                                    self.qr_title_input.clear();
                                                    self.qr_content_input.clear();
                                                    let _ = self.worker.cmd_tx.send(
                                                        UiCommand::SaveConfig(Box::new(
                                                            self.config.clone(),
                                                        )),
                                                    );
                                                }
                                                if self.qr_edit_idx.is_some()
                                                    && ui.button("Hủy sửa").clicked()
                                                {
                                                    self.qr_edit_idx = None;
                                                    self.qr_shortcut_input.clear();
                                                    self.qr_title_input.clear();
                                                    self.qr_content_input.clear();
                                                }
                                            });
                                        },
                                    );
                                }

                                SettingsTab::CloudVault => {
                                    // Storage & Cache Overview
                                    settings_card(ui, &p, "Tổng quan lưu trữ & Hàng đợi E2EE", |ui| {
                                        ui.label(format!(
                                            "Hội thoại: {}  •  Tin nhắn: {} (chưa sync: {})  •  Chưa đọc: {}",
                                            self.store_stats.total_threads,
                                            self.store_stats.total_messages,
                                            self.store_stats.unsynced_messages,
                                            self.store_stats.total_unread
                                        ));
                                        ui.label(format!(
                                            "Media lập chỉ mục: {} file ({:.2} MB)  •  Đang chờ đẩy E2EE Vault: {}",
                                            self.store_stats.total_media_blobs,
                                            self.store_stats.total_media_bytes as f64 / (1024.0 * 1024.0),
                                            self.store_stats.pending_vault_media
                                        ));
                                        ui.label(format!(
                                            "Cache gốc cục bộ: {:.2} / {:.0} MB ({} file)  •  Thumbnail WebP: {:.2} MB ({} ảnh)",
                                            self.cache_stats.total_bytes as f64 / (1024.0 * 1024.0),
                                            self.cache_stats.max_bytes as f64 / (1024.0 * 1024.0),
                                            self.cache_stats.file_count,
                                            self.cache_stats.thumb_bytes as f64 / (1024.0 * 1024.0),
                                            self.cache_stats.thumb_count,
                                        ));
                                    });

                                    ui.add_space(10.0);

                                    // E2EE Vault Unlock & Windows DPAPI Auto-Unlock
                                    settings_card(
                                        ui,
                                        &p,
                                        "Mở khóa Kho E2EE & Tự động mở khóa (Windows DPAPI)",
                                        |ui| {
                                            let has_saved_dpapi = !self
                                                .config
                                                .sync
                                                .saved_vault_passphrase
                                                .trim()
                                                .is_empty();
                                            let status = if self.vault_unlocked {
                                                if has_saved_dpapi {
                                                    RichText::new(
                                                        "● Đã mở khóa (🔑 Tự mở khóa Windows DPAPI đang bật) — tự động mã hóa & đồng bộ nền",
                                                    )
                                                    .color(p.online_green)
                                                    .strong()
                                                } else {
                                                    RichText::new(
                                                        "● Đã mở khóa phiên này — tự động mã hóa & đồng bộ lên kho đám mây",
                                                    )
                                                    .color(p.online_green)
                                                    .strong()
                                                }
                                            } else {
                                                RichText::new(
                                                    "🔒 Đang khóa — nhập mật khẩu 1 lần & bật DPAPI để lần sau mở app tự động mở khóa",
                                                )
                                                .color(p.warn_amber)
                                            };
                                            ui.label(status);
                                            ui.add_space(4.0);

                                            if !self.vault_unlocked {
                                                let mut trigger_unlock = false;
                                                ui.horizontal(|ui| {
                                                    ui.label("Mật khẩu E2EE:");
                                                    let resp = ui.add(
                                                        TextEdit::singleline(
                                                            &mut self.vault_passphrase_input,
                                                        )
                                                        .password(true)
                                                        .desired_width(260.0),
                                                    );
                                                    if resp.lost_focus()
                                                        && ui.input(|i| i.key_pressed(Key::Enter))
                                                    {
                                                        trigger_unlock = true;
                                                    }
                                                    let btn = Button::new(
                                                        RichText::new("Mở khóa Vault")
                                                            .color(Color32::WHITE)
                                                            .strong(),
                                                    )
                                                    .fill(p.accent);
                                                    if ui.add(btn).clicked() {
                                                        trigger_unlock = true;
                                                    }
                                                });
                                                ui.add_space(3.0);
                                                ui.checkbox(
                                                    &mut self.vault_remember_dpapi,
                                                    "Tự động mở khóa khi khởi động (nhớ mật khẩu bọc Windows DPAPI an toàn trên máy này)",
                                                );
                                                ui.label(
                                                    RichText::new(
                                                        "Mật khẩu được mã hóa bằng Windows DPAPI gắn với tài khoản Windows hiện tại — không bao giờ lưu dạng chữ thường trong config.toml.",
                                                    )
                                                    .small()
                                                    .color(p.text_muted),
                                                );
                                                if trigger_unlock
                                                    && !self
                                                        .vault_passphrase_input
                                                        .trim()
                                                        .is_empty()
                                                {
                                                    let pass = std::mem::take(
                                                        &mut self.vault_passphrase_input,
                                                    );
                                                    let _ = self.worker.cmd_tx.send(
                                                        UiCommand::UnlockVault {
                                                            passphrase: pass,
                                                            remember_dpapi: self
                                                                .vault_remember_dpapi,
                                                        },
                                                    );
                                                }
                                            } else {
                                                ui.horizontal_wrapped(|ui| {
                                                    let btn = Button::new(
                                                        RichText::new("Đồng bộ E2EE ngay")
                                                            .color(Color32::WHITE)
                                                            .strong(),
                                                    )
                                                    .fill(p.accent);
                                                    if ui.add(btn).clicked() {
                                                        let _ = self
                                                            .worker
                                                            .cmd_tx
                                                            .send(UiCommand::SyncNow);
                                                    }
                                                    if ui.button("Khóa Vault").clicked() {
                                                        let _ = self
                                                            .worker
                                                            .cmd_tx
                                                            .send(UiCommand::LockVault);
                                                    }
                                                    if has_saved_dpapi
                                                        && ui
                                                            .button("Quên mật khẩu DPAPI đã lưu")
                                                            .clicked()
                                                    {
                                                        let _ = self.worker.cmd_tx.send(
                                                            UiCommand::ForgetSavedVaultPassphrase,
                                                        );
                                                    }
                                                });
                                                if let Some(ref summary) = self.last_sync_summary {
                                                    ui.add_space(4.0);
                                                    ui.add(
                                                        egui::Label::new(
                                                            RichText::new(summary)
                                                                .small()
                                                                .color(p.text_muted),
                                                        )
                                                        .wrap(),
                                                    );
                                                }
                                            }
                                        },
                                    );

                                    ui.add_space(10.0);

                                    // Multi-Backend Cloud Storage Config
                                    settings_card(
                                        ui,
                                        &p,
                                        "Kho lưu trữ đám mây (Google Drive 5TB / OneDrive 5TB / S3-R2 / Cục bộ)",
                                        |ui| {
                                            ui.checkbox(
                                                &mut self.config.sync.auto_archive_media,
                                                "Tự động đẩy bản sao E2EE ảnh/tệp lên Vault trước khi link Zalo hết hạn",
                                            );
                                            ui.horizontal(|ui| {
                                                ui.label("Chu kỳ tự đồng bộ E2EE khi mở khóa Vault (giây, 0 = tắt):");
                                                ui.add(
                                                    egui::DragValue::new(
                                                        &mut self.config.sync.auto_sync_interval_secs,
                                                    )
                                                    .range(0..=3600)
                                                    .speed(5),
                                                );
                                            });
                                            ui.add_space(6.0);
                                            ui.horizontal_wrapped(|ui| {
                                                ui.label(RichText::new("Nơi lưu kho E2EE:").strong());
                                                for (backend, label) in [
                                                    (StorageBackend::Local, "📁 Cục bộ / NAS"),
                                                    (StorageBackend::OneDrive, "☁ OneDrive (5TB)"),
                                                    (StorageBackend::GoogleDrive, "▲ Google Drive (5TB)"),
                                                    (StorageBackend::S3, "🗄 S3 / R2 / MinIO"),
                                                ] {
                                                    let active = self.config.sync.backend == backend;
                                                    let btn = Button::new(RichText::new(label).color(
                                                        if active {
                                                            Color32::WHITE
                                                        } else {
                                                            p.text_primary
                                                        },
                                                    ))
                                                    .fill(if active { p.accent } else { p.input_bg });
                                                    if ui.add(btn).clicked() {
                                                        self.config.sync.backend = backend;
                                                        self.config.sync.use_s3_sync =
                                                            backend == StorageBackend::S3;
                                                    }
                                                }
                                            });
                                            ui.add_space(6.0);

                                            match self.config.sync.backend {
                                                StorageBackend::Local => {
                                                    ui.add(
                                                        egui::Label::new(
                                                            RichText::new(
                                                                "Lưu bản sao mã hóa E2EE ngay tại thư mục cục bộ (vault_hot & vault_cold).",
                                                            )
                                                            .small()
                                                            .color(p.text_muted),
                                                        )
                                                        .wrap(),
                                                    );
                                                }
                                                StorageBackend::OneDrive => {
                                                    ui.separator();
                                                    let connected =
                                                        self.config.sync.onedrive.is_connected();
                                                    if connected {
                                                        let acc = if self
                                                            .config
                                                            .sync
                                                            .onedrive
                                                            .account_label
                                                            .is_empty()
                                                        {
                                                            "Đã kết nối OneDrive".to_string()
                                                        } else {
                                                            self.config
                                                                .sync
                                                                .onedrive
                                                                .account_label
                                                                .clone()
                                                        };
                                                        ui.label(
                                                            RichText::new(format!("● {acc}"))
                                                                .color(p.online_green)
                                                                .strong(),
                                                        );
                                                    } else {
                                                        ui.add(
                                                            egui::Label::new(
                                                                RichText::new(
                                                                    "Chưa đăng nhập OneDrive (hỗ trợ tài khoản cá nhân & Microsoft 365 5TB).",
                                                                )
                                                                .color(p.warn_amber),
                                                            )
                                                            .wrap(),
                                                        );
                                                    }
                                                    ui.add_space(4.0);
                                                    ui.horizontal(|ui| {
                                                        ui.label("Thư mục kho trên OneDrive:");
                                                        ui.add(
                                                            TextEdit::singleline(
                                                                &mut self
                                                                    .config
                                                                    .sync
                                                                    .onedrive
                                                                    .root_folder,
                                                            )
                                                            .desired_width(240.0),
                                                        );
                                                    });
                                                    ui.horizontal(|ui| {
                                                        ui.label("Microsoft App Client ID:");
                                                        ui.add(
                                                            TextEdit::singleline(
                                                                &mut self
                                                                    .config
                                                                    .sync
                                                                    .onedrive
                                                                    .client_id,
                                                            )
                                                            .desired_width(320.0)
                                                            .hint_text(
                                                                "xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx",
                                                            ),
                                                        );
                                                    });
                                                    ui.add(
                                                        egui::Label::new(
                                                            RichText::new(
                                                                "Hướng dẫn nhanh (1 lần): vào portal.azure.com -> App registrations -> New registration -> Redirect URI (Public client/native): http://localhost -> dán Application (client) ID vào trên.",
                                                            )
                                                            .small()
                                                            .color(p.text_muted),
                                                        )
                                                        .wrap(),
                                                    );
                                                    ui.add_space(4.0);
                                                    ui.horizontal_wrapped(|ui| {
                                                        let login_btn = Button::new(
                                                            RichText::new(
                                                                "🔑 Đăng nhập OneDrive qua trình duyệt",
                                                            )
                                                            .color(Color32::WHITE)
                                                            .strong(),
                                                        )
                                                        .fill(p.accent);
                                                        if ui
                                                            .add_enabled(
                                                                !self
                                                                    .config
                                                                    .sync
                                                                    .onedrive
                                                                    .client_id
                                                                    .trim()
                                                                    .is_empty(),
                                                                login_btn,
                                                            )
                                                            .clicked()
                                                        {
                                                            let _ = self.worker.cmd_tx.send(
                                                                UiCommand::ConnectCloudOAuth {
                                                                    provider:
                                                                        OAuthProvider::OneDrive,
                                                                    client_id: self
                                                                        .config
                                                                        .sync
                                                                        .onedrive
                                                                        .client_id
                                                                        .clone(),
                                                                    client_secret: self
                                                                        .config
                                                                        .sync
                                                                        .onedrive
                                                                        .client_secret
                                                                        .clone(),
                                                                    root_folder: self
                                                                        .config
                                                                        .sync
                                                                        .onedrive
                                                                        .root_folder
                                                                        .clone(),
                                                                },
                                                            );
                                                        }
                                                        if connected {
                                                            if ui
                                                                .button("↻ Kiểm tra dung lượng")
                                                                .clicked()
                                                            {
                                                                let _ = self.worker.cmd_tx.send(
                                                                    UiCommand::TestCloudStorage,
                                                                );
                                                            }
                                                            if ui.button("Ngắt kết nối").clicked() {
                                                                let _ = self.worker.cmd_tx.send(
                                                                    UiCommand::DisconnectCloudOAuth(
                                                                        OAuthProvider::OneDrive,
                                                                    ),
                                                                );
                                                            }
                                                        }
                                                    });
                                                }
                                                StorageBackend::GoogleDrive => {
                                                    ui.separator();
                                                    let connected =
                                                        self.config.sync.gdrive.is_connected();
                                                    if connected {
                                                        let acc = if self
                                                            .config
                                                            .sync
                                                            .gdrive
                                                            .account_label
                                                            .is_empty()
                                                        {
                                                            "Đã kết nối Google Drive".to_string()
                                                        } else {
                                                            self.config
                                                                .sync
                                                                .gdrive
                                                                .account_label
                                                                .clone()
                                                        };
                                                        ui.label(
                                                            RichText::new(format!("● {acc}"))
                                                                .color(p.online_green)
                                                                .strong(),
                                                        );
                                                    } else {
                                                        ui.add(
                                                            egui::Label::new(
                                                                RichText::new(
                                                                    "Chưa đăng nhập Google Drive (dùng quyền tối thiểu drive.file — chỉ truy cập thư mục ZaloRust tạo ra).",
                                                                )
                                                                .color(p.warn_amber),
                                                            )
                                                            .wrap(),
                                                        );
                                                    }
                                                    ui.add_space(4.0);
                                                    ui.horizontal(|ui| {
                                                        ui.label("Thư mục kho trên Drive:");
                                                        ui.add(
                                                            TextEdit::singleline(
                                                                &mut self
                                                                    .config
                                                                    .sync
                                                                    .gdrive
                                                                    .root_folder,
                                                            )
                                                            .desired_width(240.0),
                                                        );
                                                    });
                                                    ui.horizontal(|ui| {
                                                        ui.label("Google OAuth Client ID:");
                                                        ui.add(
                                                            TextEdit::singleline(
                                                                &mut self
                                                                    .config
                                                                    .sync
                                                                    .gdrive
                                                                    .client_id,
                                                            )
                                                            .desired_width(340.0)
                                                            .hint_text(
                                                                "xxxx.apps.googleusercontent.com",
                                                            ),
                                                        );
                                                    });
                                                    ui.horizontal(|ui| {
                                                        ui.label("Google Client Secret (nếu có):");
                                                        ui.add(
                                                            TextEdit::singleline(
                                                                &mut self
                                                                    .config
                                                                    .sync
                                                                    .gdrive
                                                                    .client_secret,
                                                            )
                                                            .password(true)
                                                            .desired_width(260.0),
                                                        );
                                                    });
                                                    ui.add(
                                                        egui::Label::new(
                                                            RichText::new(
                                                                "Hướng dẫn nhanh (1 lần): vào console.cloud.google.com -> bật Google Drive API -> Clients -> Create client (Desktop app) -> dán Client ID & Client Secret vào trên.",
                                                            )
                                                            .small()
                                                            .color(p.text_muted),
                                                        )
                                                        .wrap(),
                                                    );
                                                    ui.add_space(4.0);
                                                    ui.horizontal_wrapped(|ui| {
                                                        let login_btn = Button::new(
                                                            RichText::new(
                                                                "🔑 Đăng nhập Google Drive qua trình duyệt",
                                                            )
                                                            .color(Color32::WHITE)
                                                            .strong(),
                                                        )
                                                        .fill(p.accent);
                                                        if ui
                                                            .add_enabled(
                                                                !self
                                                                    .config
                                                                    .sync
                                                                    .gdrive
                                                                    .client_id
                                                                    .trim()
                                                                    .is_empty(),
                                                                login_btn,
                                                            )
                                                            .clicked()
                                                        {
                                                            let _ = self.worker.cmd_tx.send(
                                                                UiCommand::ConnectCloudOAuth {
                                                                    provider:
                                                                        OAuthProvider::GoogleDrive,
                                                                    client_id: self
                                                                        .config
                                                                        .sync
                                                                        .gdrive
                                                                        .client_id
                                                                        .clone(),
                                                                    client_secret: self
                                                                        .config
                                                                        .sync
                                                                        .gdrive
                                                                        .client_secret
                                                                        .clone(),
                                                                    root_folder: self
                                                                        .config
                                                                        .sync
                                                                        .gdrive
                                                                        .root_folder
                                                                        .clone(),
                                                                },
                                                            );
                                                        }
                                                        if connected {
                                                            if ui
                                                                .button("↻ Kiểm tra dung lượng")
                                                                .clicked()
                                                            {
                                                                let _ = self.worker.cmd_tx.send(
                                                                    UiCommand::TestCloudStorage,
                                                                );
                                                            }
                                                            if ui.button("Ngắt kết nối").clicked() {
                                                                let _ = self.worker.cmd_tx.send(
                                                                    UiCommand::DisconnectCloudOAuth(
                                                                        OAuthProvider::GoogleDrive,
                                                                    ),
                                                                );
                                                            }
                                                        }
                                                    });
                                                }
                                                StorageBackend::S3 => {
                                                    ui.separator();
                                                    ui.label(
                                                        RichText::new(
                                                            "Tầng nóng (Tin nhắn + Thumbnail WebP — R2 Free / MinIO)",
                                                        )
                                                        .strong(),
                                                    );
                                                    s3_fields(ui, &mut self.config.sync.hot_s3);
                                                    ui.separator();
                                                    ui.label(
                                                        RichText::new(
                                                            "Tầng lạnh (Ảnh/Video/Tệp gốc 50–500GB — B2 / MinIO / R2)",
                                                        )
                                                        .strong(),
                                                    );
                                                    s3_fields(ui, &mut self.config.sync.cold_s3);
                                                }
                                            }

                                            if !self.cloud_status.is_empty() {
                                                ui.add_space(4.0);
                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new(&self.cloud_status)
                                                            .small()
                                                            .color(p.text_secondary),
                                                    )
                                                    .wrap(),
                                                );
                                            }
                                        },
                                    );
                                }

                                SettingsTab::PhoneSync => {
                                    settings_card(
                                        ui,
                                        &p,
                                        "Đồng bộ lịch sử tin nhắn từ Điện thoại (iOS / Pure-Rust Sync V2)",
                                        |ui| {
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(
                                                        "Kéo trực tiếp lịch sử hội thoại & tin nhắn từ Zalo trên iPhone sang ZaloBT bằng giao thức mã hóa đầu cuối Curve25519 + XEdDSA + ChaCha20-Poly1305 thuần Rust.",
                                                    )
                                                    .color(p.text_secondary),
                                                )
                                                .wrap(),
                                            );
                                            ui.add_space(6.0);
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(
                                                        "Cách dùng: 1) Đảm bảo ZaloBT đang Trực tuyến  •  2) Bấm nút 'Đồng bộ từ điện thoại' bên dưới  •  3) Mở Zalo trên iPhone và bấm 'Đồng bộ ngay' khi thông báo hiện lên.",
                                                    )
                                                    .small()
                                                    .color(p.text_muted),
                                                )
                                                .wrap(),
                                            );
                                            ui.add_space(8.0);

                                            ui.horizontal_wrapped(|ui| {
                                                ui.label("Phạm vi kéo tin:");
                                                for (limit, label) in [
                                                    (50usize, "50 hội thoại mới nhất"),
                                                    (150usize, "150 hội thoại mới nhất"),
                                                    (0usize, "Toàn bộ hội thoại"),
                                                ] {
                                                    let active = self.phone_sync_limit == limit;
                                                    let btn = Button::new(RichText::new(label).color(
                                                        if active {
                                                            Color32::WHITE
                                                        } else {
                                                            p.text_primary
                                                        },
                                                    ))
                                                    .fill(if active { p.accent } else { p.input_bg });
                                                    if ui
                                                        .add_enabled(
                                                            !self.phone_sync_progress.running,
                                                            btn,
                                                        )
                                                        .clicked()
                                                    {
                                                        self.phone_sync_limit = limit;
                                                    }
                                                }
                                            });
                                            ui.add_space(8.0);

                                            let can_start = self.logged_in
                                                && matches!(self.ws_status, LinkStatus::Online)
                                                && !self.phone_sync_progress.running;
                                            ui.horizontal_wrapped(|ui| {
                                                let start_btn = Button::new(
                                                    RichText::new("📱 Bắt đầu đồng bộ từ điện thoại")
                                                        .color(Color32::WHITE)
                                                        .strong(),
                                                )
                                                .fill(if can_start { p.accent } else { p.text_muted })
                                                .min_size(Vec2::new(240.0, 34.0));
                                                if ui.add_enabled(can_start, start_btn).clicked() {
                                                    self.phone_sync_progress.running = true;
                                                    self.phone_sync_progress.progress = 0.04;
                                                    self.phone_sync_progress.status =
                                                        "⏳ Đang gửi lệnh đồng bộ tới máy chủ Zalo & iPhone..."
                                                            .into();
                                                    let _ = self.worker.cmd_tx.send(
                                                        UiCommand::StartPhoneSync {
                                                            max_conversations: self
                                                                .phone_sync_limit,
                                                        },
                                                    );
                                                }
                                                let cloud_btn = Button::new(
                                                    RichText::new("⚡ Tải nhanh tin mới (Zalo Cloud)")
                                                        .color(p.text_primary),
                                                )
                                                .fill(p.input_bg)
                                                .min_size(Vec2::new(220.0, 34.0));
                                                if ui
                                                    .add_enabled(
                                                        self.logged_in
                                                            && !self.phone_sync_progress.running,
                                                        cloud_btn,
                                                    )
                                                    .clicked()
                                                {
                                                    self.status_banner =
                                                        "Đang kéo tin mới nhất & cập nhật danh bạ từ Zalo Cloud..."
                                                            .into();
                                                    let _ = self
                                                        .worker
                                                        .cmd_tx
                                                        .send(UiCommand::RefreshDirectory);
                                                }
                                                if self.phone_sync_progress.running {
                                                    let stop_btn = Button::new(
                                                        RichText::new("⏹ Dừng đồng bộ")
                                                            .color(Color32::WHITE)
                                                            .strong(),
                                                    )
                                                    .fill(p.badge_red)
                                                    .min_size(Vec2::new(130.0, 34.0));
                                                    if ui.add(stop_btn).clicked() {
                                                        let _ = self
                                                            .worker
                                                            .cmd_tx
                                                            .send(UiCommand::CancelPhoneSync);
                                                    }
                                                }
                                            });
                                            if self.logged_in
                                                && !matches!(self.ws_status, LinkStatus::Online)
                                            {
                                                ui.add_space(4.0);
                                                ui.label(
                                                    RichText::new(
                                                        "⚠ ZaloBT đang kết nối lại WebSocket — chờ biểu tượng Trực tuyến (xanh) để bật nút đồng bộ điện thoại.",
                                                    )
                                                    .small()
                                                    .color(p.warn_amber),
                                                );
                                            }

                                            ui.add_space(10.0);
                                            if self.phone_sync_progress.running
                                                || self.phone_sync_progress.progress > 0.0
                                            {
                                                ui.add(
                                                    egui::ProgressBar::new(
                                                        self.phone_sync_progress.progress,
                                                    )
                                                    .show_percentage()
                                                    .animate(self.phone_sync_progress.running),
                                                );
                                                ui.add_space(4.0);
                                            }
                                            ui.label(format!(
                                                "Hội thoại đã phát hiện: {}  •  Tin nhắn mới đã nạp: {}",
                                                self.phone_sync_progress.discovered_convs,
                                                self.phone_sync_progress.imported_messages
                                            ));
                                            ui.add_space(4.0);
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(&self.phone_sync_progress.status)
                                                        .color(if self.phone_sync_progress.status.starts_with('✓') {
                                                            p.online_green
                                                        } else if self.phone_sync_progress.status.starts_with('✗') {
                                                            p.badge_red
                                                        } else {
                                                            p.text_primary
                                                        }),
                                                )
                                                .wrap(),
                                            );
                                        },
                                    );
                                }

                                SettingsTab::Updates => {
                                    settings_card(
                                        ui,
                                        &p,
                                        "Cập nhật phần mềm tự động (Xác thực SHA-256)",
                                        |ui| {
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(&self.update_status).color(
                                                        if self.available_update.is_some() {
                                                            p.online_green
                                                        } else {
                                                            p.text_secondary
                                                        },
                                                    ),
                                                )
                                                .wrap(),
                                            );
                                            ui.add_space(4.0);
                                            ui.checkbox(
                                                &mut self.config.desktop.auto_check_updates,
                                                "Tự động kiểm tra phiên bản mới khi khởi động & định kỳ mỗi 2 giờ",
                                            );
                                            ui.checkbox(
                                                &mut self.config.desktop.auto_install_updates,
                                                "Tự động tải, xác thực SHA-256 và cài đặt ngay khi phát hiện bản phát hành mới",
                                            );
                                            ui.horizontal(|ui| {
                                                ui.label("URL cập nhật (GitHub Releases API hoặc JSON):");
                                                ui.add(
                                                    TextEdit::singleline(
                                                        &mut self
                                                            .config
                                                            .desktop
                                                            .update_manifest_url,
                                                    )
                                                    .desired_width(340.0)
                                                    .hint_text(
                                                        "https://api.github.com/repos/<owner>/zalorust/releases/latest",
                                                    ),
                                                );
                                            });
                                            ui.add_space(6.0);
                                            ui.horizontal(|ui| {
                                                if ui
                                                    .add_enabled(
                                                        !self.update_busy,
                                                        Button::new("Kiểm tra cập nhật ngay"),
                                                    )
                                                    .clicked()
                                                {
                                                    let _ = self.worker.cmd_tx.send(
                                                        UiCommand::SaveConfig(Box::new(
                                                            self.config.clone(),
                                                        )),
                                                    );
                                                    self.update_busy = true;
                                                    self.update_status =
                                                        "Đang kiểm tra phiên bản mới...".into();
                                                    let _ = self
                                                        .worker
                                                        .cmd_tx
                                                        .send(UiCommand::CheckForUpdates);
                                                }
                                                if let Some(info) = self.available_update.clone() {
                                                    let install_btn = Button::new(
                                                        RichText::new(format!(
                                                            "⬇ Tải & Cài đặt v{} (SHA-256)",
                                                            info.version
                                                        ))
                                                        .color(Color32::WHITE)
                                                        .strong(),
                                                    )
                                                    .fill(p.accent);
                                                    if ui
                                                        .add_enabled(!self.update_busy, install_btn)
                                                        .clicked()
                                                    {
                                                        self.update_busy = true;
                                                        self.update_status = format!(
                                                            "Đang tải v{} và kiểm tra chữ ký SHA-256...",
                                                            info.version
                                                        );
                                                        let _ = self
                                                            .worker
                                                            .cmd_tx
                                                            .send(UiCommand::InstallUpdate(info));
                                                    }
                                                }
                                            });
                                            if let Some(ref info) = self.available_update {
                                                if !info.notes.trim().is_empty() {
                                                    ui.add_space(4.0);
                                                    ui.add(
                                                        egui::Label::new(
                                                            RichText::new(truncate_chars(
                                                                &info.notes,
                                                                280,
                                                            ))
                                                            .small()
                                                            .color(p.text_muted),
                                                        )
                                                        .wrap(),
                                                    );
                                                }
                                            }
                                        },
                                    );
                                }
                            }

                            ui.add_space(12.0);
                            ui.horizontal_wrapped(|ui| {
                                let save_btn = Button::new(
                                    RichText::new("Lưu cấu hình ra config.toml")
                                        .color(Color32::WHITE)
                                        .strong(),
                                )
                                .fill(p.accent)
                                .min_size(Vec2::new(210.0, 36.0));
                                if ui.add(save_btn).clicked() {
                                    let _ = self
                                        .worker
                                        .cmd_tx
                                        .send(UiCommand::SaveConfig(Box::new(self.config.clone())));
                                }
                                ui.add_space(8.0);
                                if let Some(ref err) = self.error_banner {
                                    ui.add(
                                        egui::Label::new(RichText::new(err).color(p.badge_red))
                                            .wrap(),
                                    );
                                } else {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&self.status_banner)
                                                .color(p.text_secondary),
                                        )
                                        .wrap(),
                                    );
                                }
                            });
                            ui.add_space(24.0);
                        });
                    });
                });
        });
    }
    fn render_dashboard_view(&mut self, ctx: &egui::Context) {
        let p = self.palette;
        let now_local = Local::now();
        let hour = now_local.hour();
        let greeting = if (5..12).contains(&hour) {
            "Chào buổi sáng"
        } else if (12..18).contains(&hour) {
            "Chào buổi chiều"
        } else {
            "Chào buổi tối"
        };
        let own_name = self.friendly_own_name().to_string();
        let time_label = now_local.format("%H:%M  •  %d/%m/%Y").to_string();
        let tagline = if self.config.desktop.personal_tagline.trim().is_empty() {
            "Không gian Zalo cá nhân siêu nhẹ, bảo mật E2EE & lưu trữ bền vững".to_string()
        } else {
            self.config.desktop.personal_tagline.trim().to_string()
        };

        let mut jump_thread: Option<String> = None;
        let mut mark_read_thread: Option<String> = None;
        let mut unstar_msg_id: Option<String> = None;
        let mut open_my_docs = false;
        let mut open_unread_tab = false;
        let mut open_vault_tab = false;
        let mut dash_emoji_reqs: Vec<String> = Vec::new();
        let mut dash_avatar_reqs: Vec<(String, String)> = Vec::new();

        let my_docs_id = self.find_my_documents_id();
        let my_docs_thread = my_docs_id
            .as_deref()
            .and_then(|id| self.threads.iter().find(|t| t.id == id))
            .cloned();

        let unread_threads: Vec<ThreadRecord> = self
            .threads
            .iter()
            .filter(|t| t.unread_count > 0)
            .take(6)
            .cloned()
            .collect();

        egui::CentralPanel::default()
            .frame(Frame::new().fill(p.chat_bg))
            .show(ctx, |ui| {
                let dash_wp_active =
                    self.config.desktop.wallpaper_on_dashboard && self.wallpaper_tex.is_some();
                if dash_wp_active {
                    if let Some(ref tex) = self.wallpaper_tex {
                        wallpaper::paint_wallpaper(
                            ui.painter(),
                            ui.max_rect(),
                            tex,
                            self.wallpaper_ambient_tex.as_ref(),
                            &p,
                            self.config.desktop.wallpaper_fit,
                            self.config.desktop.wallpaper_position,
                            self.config.desktop.wallpaper_opacity,
                        );
                    }
                }
                let mut p = p;
                let card_alpha = self.config.desktop.wallpaper_card_alpha;
                egui::ScrollArea::vertical()
                    .id_salt("zalobt_dashboard_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let pad = 26.0;
                        let max_w = (ui.available_width() - pad * 2.0).clamp(580.0, 1060.0);
                        ui.vertical_centered(|ui| {
                            ui.set_width(max_w);
                            ui.add_space(18.0);

                            // ── TẦNG 1: Hero Banner Gọn + Nút Chat & My Documents + Banner Sinh nhật/Nhắc hẹn ──
                            let hero_base = if p.dark {
                                Color32::from_rgb(
                                    p.surface_bg.r().saturating_add(6),
                                    p.surface_bg.g().saturating_add(12),
                                    p.surface_bg.b().saturating_add(16),
                                )
                            } else {
                                p.surface_bg
                            };
                            let hero_bg =
                                wallpaper::frosted_surface(hero_base, dash_wp_active, card_alpha);
                            p.surface_bg = wallpaper::frosted_surface(
                                p.surface_bg,
                                dash_wp_active,
                                card_alpha,
                            );
                            p.input_bg = wallpaper::frosted_surface(
                                p.input_bg,
                                dash_wp_active,
                                (card_alpha + 0.14).clamp(0.35, 0.96),
                            );
                            p.sidebar_hover = wallpaper::frosted_surface(
                                p.sidebar_hover,
                                dash_wp_active,
                                (card_alpha + 0.18).clamp(0.40, 0.96),
                            );
                            Frame::new()
                                .fill(hero_bg)
                                .stroke(Stroke::new(1.2_f32, p.accent.gamma_multiply(0.45)))
                                .corner_radius(CornerRadius::same(16))
                                .inner_margin(Margin::symmetric(20, 15))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.horizontal(|ui| {
                                        let (ava_r, _) = ui.allocate_exact_size(
                                            Vec2::splat(56.0),
                                            Sense::hover(),
                                        );
                                        ui.painter().circle_stroke(
                                            ava_r.center(),
                                            27.0,
                                            Stroke::new(2.2_f32, p.accent),
                                        );
                                        theme::draw_avatar(
                                            ui,
                                            ava_r.center(),
                                            24.5,
                                            &self.uid,
                                            &own_name,
                                            false,
                                            self.avatars.peek(&self.uid),
                                            hero_bg,
                                        );
                                        let online_col = match &self.ws_status {
                                            LinkStatus::Online => p.online_green,
                                            LinkStatus::Connecting
                                            | LinkStatus::Reconnecting { .. } => p.warn_amber,
                                            LinkStatus::AuthRejected { .. } => p.badge_red,
                                        };
                                        let dot = Pos2::new(ava_r.max.x - 7.0, ava_r.max.y - 7.0);
                                        ui.painter().circle_filled(dot, 7.2, hero_bg);
                                        ui.painter().circle_filled(dot, 5.2, online_col);

                                        ui.add_space(12.0);
                                        ui.vertical(|ui| {
                                            ui.horizontal(|ui| {
                                                ui.label(
                                                    RichText::new(format!("{greeting}, {own_name} ✨"))
                                                        .size(19.5)
                                                        .strong()
                                                        .color(p.text_primary),
                                                );
                                                ui.add_space(6.0);
                                                Frame::new()
                                                    .fill(p.input_bg)
                                                    .corner_radius(CornerRadius::same(10))
                                                    .inner_margin(Margin::symmetric(8, 2))
                                                    .show(ui, |ui| {
                                                        ui.label(
                                                            RichText::new(format!(
                                                                "v{}",
                                                                updater::CURRENT_VERSION
                                                            ))
                                                            .small()
                                                            .strong()
                                                            .color(p.accent),
                                                        );
                                                    });
                                                ui.add_space(4.0);
                                                let (st_txt, st_col) = match &self.ws_status {
                                                    LinkStatus::Online => {
                                                        ("● Trực tuyến", p.online_green)
                                                    }
                                                    LinkStatus::Connecting => {
                                                        ("● Đang kết nối", p.warn_amber)
                                                    }
                                                    LinkStatus::Reconnecting { .. } => {
                                                        ("● Kết nối lại", p.warn_amber)
                                                    }
                                                    LinkStatus::AuthRejected { .. } => {
                                                        ("● Hết phiên", p.badge_red)
                                                    }
                                                };
                                                Frame::new()
                                                    .fill(p.input_bg)
                                                    .corner_radius(CornerRadius::same(10))
                                                    .inner_margin(Margin::symmetric(8, 2))
                                                    .show(ui, |ui| {
                                                        ui.label(
                                                            RichText::new(st_txt)
                                                                .small()
                                                                .strong()
                                                                .color(st_col),
                                                        );
                                                    });
                                            });
                                            ui.add_space(2.0);
                                            ui.label(
                                                RichText::new(format!("{time_label}  •  {tagline}"))
                                                    .small()
                                                    .color(p.text_secondary),
                                            );
                                        });

                                        ui.with_layout(
                                            Layout::right_to_left(Align::Center),
                                            |ui| {
                                                let chat_btn = Button::new(
                                                    RichText::new("💬 Vào Trò chuyện")
                                                        .color(Color32::WHITE)
                                                        .strong(),
                                                )
                                                .fill(p.accent)
                                                .corner_radius(CornerRadius::same(10))
                                                .min_size(Vec2::new(142.0, 36.0));
                                                if ui
                                                    .add(chat_btn)
                                                    .on_hover_text("Mở giao diện trò chuyện (Alt+2)")
                                                    .clicked()
                                                {
                                                    self.tab = ActiveTab::Chat;
                                                }
                                                ui.add_space(8.0);
                                                let docs_btn = Button::new(
                                                    RichText::new("📁 My Documents")
                                                        .color(p.text_primary)
                                                        .strong(),
                                                )
                                                .fill(p.input_bg)
                                                .stroke(Stroke::new(1.0_f32, p.border))
                                                .corner_radius(CornerRadius::same(10))
                                                .min_size(Vec2::new(136.0, 36.0));
                                                if ui
                                                    .add(docs_btn)
                                                    .on_hover_text(
                                                        "Mở nhanh My Documents / Cloud của tôi",
                                                    )
                                                    .clicked()
                                                {
                                                    open_my_docs = true;
                                                }
                                                ui.add_space(6.0);
                                                let wp_btn = Button::new(
                                                    RichText::new("🖼").size(15.0).color(
                                                        if self.show_wallpaper_popover {
                                                            Color32::WHITE
                                                        } else {
                                                            p.text_primary
                                                        },
                                                    ),
                                                )
                                                .fill(if self.show_wallpaper_popover {
                                                    p.accent
                                                } else {
                                                    p.input_bg
                                                })
                                                .stroke(Stroke::new(1.0_f32, p.border))
                                                .corner_radius(CornerRadius::same(10))
                                                .min_size(Vec2::new(36.0, 36.0));
                                                if ui
                                                    .add(wp_btn)
                                                    .on_hover_text(
                                                        "Chọn / tùy chỉnh ảnh nền mờ nhẹ cho Dashboard & Chat",
                                                    )
                                                    .clicked()
                                                {
                                                    self.show_wallpaper_popover =
                                                        !self.show_wallpaper_popover;
                                                }
                                            },
                                        );
                                    });

                                    // Contextual Birthday / Reminder Strip (zero space when empty)
                                    if !self.dash_today_birthdays.is_empty() {
                                        ui.add_space(10.0);
                                        let bday_bg = if p.dark {
                                            Color32::from_rgb(56, 28, 44)
                                        } else {
                                            Color32::from_rgb(253, 242, 248)
                                        };
                                        Frame::new()
                                            .fill(bday_bg)
                                            .stroke(Stroke::new(
                                                1.0_f32,
                                                Color32::from_rgb(236, 72, 153).gamma_multiply(0.5),
                                            ))
                                            .corner_radius(CornerRadius::same(10))
                                            .inner_margin(Margin::symmetric(12, 7))
                                            .show(ui, |ui| {
                                                ui.horizontal_wrapped(|ui| {
                                                    ui.label(
                                                        RichText::new("🎂 Sinh nhật hôm nay:")
                                                            .small()
                                                            .strong()
                                                            .color(Color32::from_rgb(236, 72, 153)),
                                                    );
                                                    for (bid, bname, _) in
                                                        &self.dash_today_birthdays
                                                    {
                                                        if ui
                                                            .add(
                                                                Button::new(
                                                                    RichText::new(format!(
                                                                        "🎉 {bname}"
                                                                    ))
                                                                    .small()
                                                                    .strong()
                                                                    .color(p.text_primary),
                                                                )
                                                                .fill(p.surface_bg)
                                                                .corner_radius(CornerRadius::same(
                                                                    8,
                                                                )),
                                                            )
                                                            .on_hover_text(
                                                                "Bấm để mở chat gửi lời chúc sinh nhật",
                                                            )
                                                            .clicked()
                                                        {
                                                            jump_thread = Some(bid.clone());
                                                        }
                                                    }
                                                });
                                            });
                                    }
                                });

                            ui.add_space(14.0);

                            // ── TẦNG 2: 4 Thẻ KPI + Biểu đồ cột mini 7 ngày (Static Painter, 0% CPU) ──
                            let synced_msgs = self
                                .store_stats
                                .total_messages
                                .saturating_sub(self.store_stats.unsynced_messages)
                                .max(0);
                            let total_msgs = self.store_stats.total_messages.max(0);
                            let drive_pct = if total_msgs > 0 {
                                (synced_msgs as f32 / total_msgs as f32).clamp(0.0, 1.0)
                            } else {
                                0.0
                            };
                            let cache_mb =
                                self.cache_stats.total_bytes as f64 / (1024.0 * 1024.0);
                            let max_cache_mb = self.config.cache.max_disk_mb.max(1) as f64;
                            let cache_pct = (cache_mb / max_cache_mb).clamp(0.0, 1.0) as f32;
                            let thumb_mb =
                                self.cache_stats.thumb_bytes as f64 / (1024.0 * 1024.0);

                            ui.columns(4, |cols| {
                                let k0 = dashboard_kpi_card(
                                    &mut cols[0],
                                    &p,
                                    "💬 Kho Tin nhắn",
                                    &format_vi_int(total_msgs),
                                    &format!(
                                        "{} hội thoại  •  {} hôm nay",
                                        format_vi_int(self.store_stats.total_threads),
                                        format_vi_int(self.dash_today_messages)
                                    ),
                                    &format!(
                                        "Chưa đọc: {} (bấm xem)",
                                        format_vi_int(self.store_stats.total_unread)
                                    ),
                                    p.accent,
                                    None,
                                );
                                if k0.clicked() {
                                    open_unread_tab = true;
                                }

                                let vault_badge = if self.vault_unlocked {
                                    "🔓 Đã mở khóa"
                                } else {
                                    "🔒 Đang khóa"
                                };
                                let cloud_label = match self.config.sync.effective_backend() {
                                    StorageBackend::GoogleDrive => {
                                        if !self.config.sync.gdrive.account_label.is_empty() {
                                            format!(
                                                "Drive • {}",
                                                truncate_chars(
                                                    &self.config.sync.gdrive.account_label,
                                                    20
                                                )
                                            )
                                        } else {
                                            "Google Drive".into()
                                        }
                                    }
                                    StorageBackend::OneDrive => "OneDrive".into(),
                                    StorageBackend::S3 => "S3 / R2".into(),
                                    StorageBackend::Local => "Kho cục bộ".into(),
                                };
                                let k1 = dashboard_kpi_card(
                                    &mut cols[1],
                                    &p,
                                    "☁ Kho E2EE Đám mây",
                                    vault_badge,
                                    &format!(
                                        "Đã đẩy: {} / {}",
                                        format_vi_int(synced_msgs),
                                        format_vi_int(total_msgs)
                                    ),
                                    &format!(
                                        "{cloud_label} • Media: {}/{}",
                                        self.dash_vault_uploaded_media,
                                        self.dash_vault_uploaded_media
                                            + self.dash_vault_pending_media
                                    ),
                                    if self.vault_unlocked {
                                        p.online_green
                                    } else {
                                        p.warn_amber
                                    },
                                    Some(drive_pct),
                                );
                                if k1.clicked() {
                                    open_vault_tab = true;
                                }

                                dashboard_kpi_card(
                                    &mut cols[2],
                                    &p,
                                    "💾 Bộ nhớ đệm cục bộ",
                                    &format!("{cache_mb:.1} MB"),
                                    &format!(
                                        "Trần {:.0} MB • {} tệp gốc",
                                        max_cache_mb, self.cache_stats.file_count
                                    ),
                                    &format!(
                                        "Thumb WebP: {thumb_mb:.2} MB ({} ảnh)",
                                        self.cache_stats.thumb_count
                                    ),
                                    Color32::from_rgb(14, 165, 233),
                                    Some(cache_pct),
                                );

                                let group_cnt = self.threads.iter().filter(|t| t.is_group).count();
                                let dm_cnt = self.threads.len().saturating_sub(group_cnt);
                                let sync_headline = if self.phone_sync_progress.running {
                                    format!(
                                        "Sync ({:.0}%)",
                                        self.phone_sync_progress.progress * 100.0
                                    )
                                } else {
                                    format!("{} tin mới", format_vi_int(self.dash_today_messages))
                                };
                                dashboard_kpi_card(
                                    &mut cols[3],
                                    &p,
                                    "📈 Nhịp hoạt động hôm nay",
                                    &sync_headline,
                                    &format!("{group_cnt} nhóm  •  {dm_cnt} cá nhân"),
                                    if let Some(ref summary) = self.last_sync_summary {
                                        summary.as_str()
                                    } else {
                                        "Ctrl+K nhảy nhanh mọi hội thoại"
                                    },
                                    Color32::from_rgb(139, 92, 246),
                                    if self.phone_sync_progress.running {
                                        Some(self.phone_sync_progress.progress)
                                    } else {
                                        None
                                    },
                                );
                            });

                            ui.add_space(12.0);

                            // Lightweight 7-day rounded bar chart (egui::Painter, 0% idle CPU)
                            let total_7d: i64 = self
                                .dash_daily_counts_7d
                                .iter()
                                .map(|(_, c)| *c)
                                .sum();
                            settings_card(
                                ui,
                                &p,
                                &format!(
                                    "📊 Nhịp hoạt động 7 ngày gần nhất  •  Tổng: {} tin nhắn",
                                    format_vi_int(total_7d)
                                ),
                                |ui| {
                                    if self.dash_daily_counts_7d.is_empty() {
                                        ui.label(
                                            RichText::new("Đang tổng hợp thống kê 7 ngày...")
                                                .small()
                                                .color(p.text_muted),
                                        );
                                    } else {
                                        let chart_h = 92.0;
                                        let (chart_rect, _) = ui.allocate_exact_size(
                                            Vec2::new(ui.available_width(), chart_h),
                                            Sense::hover(),
                                        );
                                        let max_v = self
                                            .dash_daily_counts_7d
                                            .iter()
                                            .map(|(_, c)| *c)
                                            .max()
                                            .unwrap_or(1)
                                            .max(1);
                                        let n = self.dash_daily_counts_7d.len();
                                        let col_w = chart_rect.width() / n as f32;
                                        let bar_w = (col_w * 0.44).clamp(18.0, 52.0);
                                        let bar_top_pad = 18.0;
                                        let bar_bot_pad = 22.0;
                                        let max_bar_h =
                                            (chart_rect.height() - bar_top_pad - bar_bot_pad)
                                                .max(12.0);
                                        let base_y = chart_rect.max.y - bar_bot_pad;

                                        // Subtle baseline
                                        ui.painter().line_segment(
                                            [
                                                Pos2::new(chart_rect.min.x + 6.0, base_y),
                                                Pos2::new(chart_rect.max.x - 6.0, base_y),
                                            ],
                                            Stroke::new(1.0_f32, p.border),
                                        );

                                        for (i, (lbl, cnt)) in
                                            self.dash_daily_counts_7d.iter().enumerate()
                                        {
                                            let cx = chart_rect.min.x + col_w * (i as f32 + 0.5);
                                            let is_today = i + 1 == n;
                                            let ratio = (*cnt as f32 / max_v as f32).clamp(0.0, 1.0);
                                            let bh = if *cnt > 0 {
                                                (max_bar_h * ratio).max(6.0)
                                            } else {
                                                3.0
                                            };
                                            let b_rect = Rect::from_min_max(
                                                Pos2::new(cx - bar_w * 0.5, base_y - bh),
                                                Pos2::new(cx + bar_w * 0.5, base_y),
                                            );
                                            let hit_rect = Rect::from_min_max(
                                                Pos2::new(cx - col_w * 0.45, chart_rect.min.y),
                                                Pos2::new(cx + col_w * 0.45, chart_rect.max.y),
                                            );
                                            let col_resp = ui.interact(
                                                hit_rect,
                                                ui.id().with(("dash_7d_bar", i)),
                                                Sense::hover(),
                                            );
                                            let bar_col = if is_today {
                                                p.accent
                                            } else if col_resp.hovered() {
                                                p.accent.gamma_multiply(0.85)
                                            } else {
                                                Color32::from_rgb(59, 130, 246).gamma_multiply(0.65)
                                            };
                                            ui.painter().rect_filled(
                                                b_rect,
                                                CornerRadius {
                                                    nw: 6,
                                                    ne: 6,
                                                    sw: 2,
                                                    se: 2,
                                                },
                                                bar_col,
                                            );
                                            if *cnt > 0 {
                                                ui.painter().text(
                                                    Pos2::new(cx, b_rect.min.y - 3.0),
                                                    Align2::CENTER_BOTTOM,
                                                    format_vi_int(*cnt),
                                                    egui::FontId::proportional(10.5),
                                                    if is_today {
                                                        p.accent
                                                    } else {
                                                        p.text_secondary
                                                    },
                                                );
                                            }
                                            ui.painter().text(
                                                Pos2::new(cx, base_y + 5.0),
                                                Align2::CENTER_TOP,
                                                lbl,
                                                egui::FontId::proportional(11.0),
                                                if is_today {
                                                    p.text_primary
                                                } else {
                                                    p.text_muted
                                                },
                                            );
                                            col_resp.on_hover_text(format!(
                                                "{lbl}: {} tin nhắn",
                                                format_vi_int(*cnt)
                                            ));
                                        }
                                    }
                                },
                            );

                            ui.add_space(14.0);

                            // ── TẦNG 3: 2 Cột Bento (Thay thế hoàn toàn Điều khiển nhanh) ──
                            ui.columns(2, |cols| {
                                // CỘT TRÁI: Tin chưa đọc ưu tiên + Tệp & Ảnh gần đây
                                settings_card(
                                    &mut cols[0],
                                    &p,
                                    &format!(
                                        "🔔 Tin chưa đọc ưu tiên ({})",
                                        format_vi_int(self.store_stats.total_unread)
                                    ),
                                    |ui| {
                                        if unread_threads.is_empty() {
                                            ui.add_space(8.0);
                                            ui.vertical_centered(|ui| {
                                                ui.label(
                                                    RichText::new("✨ Bạn đã đọc hết tất cả tin nhắn!")
                                                        .color(p.online_green)
                                                        .strong(),
                                                );
                                                ui.label(
                                                    RichText::new(
                                                        "Nhấn Ctrl+K bất kỳ lúc nào để nhảy nhanh tới hội thoại.",
                                                    )
                                                    .small()
                                                    .color(p.text_muted),
                                                );
                                            });
                                            ui.add_space(8.0);
                                        } else {
                                            for t in &unread_threads {
                                                if let Some(ref url) = t.avatar {
                                                    dash_avatar_reqs.push((t.id.clone(), url.clone()));
                                                }
                                                let (row_r, row_resp) = ui.allocate_exact_size(
                                                    Vec2::new(ui.available_width(), 48.0),
                                                    Sense::click(),
                                                );
                                                if row_resp.hovered() {
                                                    ui.painter().rect_filled(
                                                        row_r,
                                                        CornerRadius::same(8),
                                                        p.sidebar_hover,
                                                    );
                                                }
                                                let ava_c = Pos2::new(
                                                    row_r.min.x + 22.0,
                                                    row_r.center().y,
                                                );
                                                theme::draw_avatar(
                                                    ui,
                                                    ava_c,
                                                    16.5,
                                                    &t.id,
                                                    &t.name,
                                                    t.is_group,
                                                    self.avatars.peek(&t.id),
                                                    p.surface_bg,
                                                );
                                                let tx_left = row_r.min.x + 46.0;
                                                let tx_right = row_r.max.x - 66.0;
                                                paint_text_with_twemoji(
                                                    ui.painter(),
                                                    Pos2::new(tx_left, row_r.min.y + 6.0),
                                                    &truncate_chars(&t.name, 26),
                                                    13.0,
                                                    p.text_primary,
                                                    tx_right,
                                                    &self.emoji_textures,
                                                    &mut dash_emoji_reqs,
                                                );
                                                let prev = clean_preview_text(
                                                    &t.last_preview,
                                                    t.is_group,
                                                );
                                                paint_text_with_twemoji(
                                                    ui.painter(),
                                                    Pos2::new(tx_left, row_r.min.y + 25.0),
                                                    &truncate_chars(&prev, 32),
                                                    11.5,
                                                    p.text_secondary,
                                                    tx_right,
                                                    &self.emoji_textures,
                                                    &mut dash_emoji_reqs,
                                                );
                                                let badge_txt = if t.unread_count > 99 {
                                                    "99+".into()
                                                } else {
                                                    t.unread_count.to_string()
                                                };
                                                let b_rect = Rect::from_center_size(
                                                    Pos2::new(
                                                        row_r.max.x - 42.0,
                                                        row_r.center().y,
                                                    ),
                                                    Vec2::new(26.0, 18.0),
                                                );
                                                ui.painter().rect_filled(
                                                    b_rect,
                                                    CornerRadius::same(9),
                                                    if t.is_muted {
                                                        p.text_muted
                                                    } else {
                                                        p.badge_red
                                                    },
                                                );
                                                ui.painter().text(
                                                    b_rect.center(),
                                                    Align2::CENTER_CENTER,
                                                    badge_txt,
                                                    egui::FontId::proportional(10.5),
                                                    Color32::WHITE,
                                                );
                                                // Tiny mark-read hit button on the far right
                                                let chk_rect = Rect::from_center_size(
                                                    Pos2::new(
                                                        row_r.max.x - 14.0,
                                                        row_r.center().y,
                                                    ),
                                                    Vec2::splat(20.0),
                                                );
                                                let chk_resp = ui.interact(
                                                    chk_rect,
                                                    ui.id().with(("dash_mark_read", &t.id)),
                                                    Sense::click(),
                                                );
                                                ui.painter().rect_filled(
                                                    chk_rect,
                                                    CornerRadius::same(6),
                                                    if chk_resp.hovered() {
                                                        p.accent
                                                    } else {
                                                        p.input_bg
                                                    },
                                                );
                                                ui.painter().text(
                                                    chk_rect.center(),
                                                    Align2::CENTER_CENTER,
                                                    "✓",
                                                    egui::FontId::proportional(11.0),
                                                    if chk_resp.hovered() {
                                                        Color32::WHITE
                                                    } else {
                                                        p.text_secondary
                                                    },
                                                );
                                                if chk_resp
                                                    .on_hover_text("Đánh dấu đã đọc")
                                                    .clicked()
                                                {
                                                    mark_read_thread = Some(t.id.clone());
                                                } else if row_resp
                                                    .on_hover_cursor(CursorIcon::PointingHand)
                                                    .clicked()
                                                {
                                                    jump_thread = Some(t.id.clone());
                                                }
                                                ui.add_space(2.0);
                                            }
                                        }
                                    },
                                );

                                cols[0].add_space(12.0);

                                if !self.starred_messages.is_empty() {
                                    settings_card(
                                        &mut cols[0],
                                        &p,
                                        &format!(
                                            "⭐ Việc cần làm đã lưu ({})",
                                            self.starred_messages.len()
                                        ),
                                        |ui| {
                                            for st in self.starred_messages.iter().take(5) {
                                                let (sr, sresp) = ui.allocate_exact_size(
                                                    Vec2::new(ui.available_width(), 42.0),
                                                    Sense::click(),
                                                );
                                                if sresp.hovered() {
                                                    ui.painter().rect_filled(
                                                        sr,
                                                        CornerRadius::same(8),
                                                        p.sidebar_hover,
                                                    );
                                                }
                                                let first_line = st
                                                    .content
                                                    .lines()
                                                    .next()
                                                    .unwrap_or(&st.content);
                                                ui.painter().text(
                                                    Pos2::new(sr.min.x + 8.0, sr.min.y + 5.0),
                                                    Align2::LEFT_TOP,
                                                    format!("⭐ {}", truncate_chars(first_line, 36)),
                                                    egui::FontId::proportional(12.5),
                                                    p.text_primary,
                                                );
                                                ui.painter().text(
                                                    Pos2::new(sr.min.x + 8.0, sr.min.y + 23.0),
                                                    Align2::LEFT_TOP,
                                                    format!(
                                                        "{} • {} • {}",
                                                        truncate_chars(&st.thread_name, 18),
                                                        truncate_chars(&st.sender_name, 12),
                                                        format_thread_time(st.ts_ms)
                                                    ),
                                                    egui::FontId::proportional(10.5),
                                                    p.text_muted,
                                                );
                                                let done_r = Rect::from_center_size(
                                                    Pos2::new(sr.max.x - 14.0, sr.center().y),
                                                    Vec2::splat(20.0),
                                                );
                                                let done_resp = ui.interact(
                                                    done_r,
                                                    ui.id().with(("dash_unstar", &st.msg_id)),
                                                    Sense::click(),
                                                );
                                                ui.painter().rect_filled(
                                                    done_r,
                                                    CornerRadius::same(6),
                                                    if done_resp.hovered() {
                                                        p.online_green
                                                    } else {
                                                        p.input_bg
                                                    },
                                                );
                                                ui.painter().text(
                                                    done_r.center(),
                                                    Align2::CENTER_CENTER,
                                                    "✓",
                                                    egui::FontId::proportional(11.0),
                                                    if done_resp.hovered() {
                                                        Color32::WHITE
                                                    } else {
                                                        p.text_secondary
                                                    },
                                                );
                                                if done_resp
                                                    .on_hover_text("Đánh dấu hoàn thành (bỏ lưu)")
                                                    .clicked()
                                                {
                                                    unstar_msg_id = Some(st.msg_id.clone());
                                                } else if sresp
                                                    .on_hover_cursor(CursorIcon::PointingHand)
                                                    .clicked()
                                                {
                                                    jump_thread = Some(st.thread_id.clone());
                                                }
                                                ui.add_space(2.0);
                                            }
                                        },
                                    );
                                    cols[0].add_space(12.0);
                                }

                                settings_card(
                                    &mut cols[0],
                                    &p,
                                    "📎 Tệp & Ảnh gần đây (bấm mở hội thoại)",
                                    |ui| {
                                        if self.dash_recent_files.is_empty() {
                                            ui.label(
                                                RichText::new("Chưa có tệp/ảnh nào gần đây.")
                                                    .small()
                                                    .color(p.text_muted),
                                            );
                                        } else {
                                            for item in self.dash_recent_files.iter().take(5) {
                                                let (ext_lbl, ext_col) = if item.msg_type
                                                    == "chat.photo"
                                                    || item.msg_type == "chat.gif"
                                                {
                                                    ("IMG", Color32::from_rgb(14, 165, 233))
                                                } else if item.msg_type == "chat.video.msg" {
                                                    ("VID", Color32::from_rgb(139, 92, 246))
                                                } else {
                                                    theme::file_ext_badge(&item.filename)
                                                };
                                                let (row_r, row_resp) = ui.allocate_exact_size(
                                                    Vec2::new(ui.available_width(), 40.0),
                                                    Sense::click(),
                                                );
                                                if row_resp.hovered() {
                                                    ui.painter().rect_filled(
                                                        row_r,
                                                        CornerRadius::same(8),
                                                        p.sidebar_hover,
                                                    );
                                                }
                                                let badge_r = Rect::from_min_size(
                                                    Pos2::new(row_r.min.x + 6.0, row_r.min.y + 6.0),
                                                    Vec2::new(34.0, 28.0),
                                                );
                                                ui.painter().rect_filled(
                                                    badge_r,
                                                    CornerRadius::same(7),
                                                    ext_col,
                                                );
                                                ui.painter().text(
                                                    badge_r.center(),
                                                    Align2::CENTER_CENTER,
                                                    ext_lbl,
                                                    egui::FontId::proportional(10.0),
                                                    Color32::WHITE,
                                                );
                                                ui.painter().text(
                                                    Pos2::new(row_r.min.x + 48.0, row_r.min.y + 5.0),
                                                    Align2::LEFT_TOP,
                                                    truncate_chars(&item.filename, 34),
                                                    egui::FontId::proportional(12.5),
                                                    p.text_primary,
                                                );
                                                ui.painter().text(
                                                    Pos2::new(
                                                        row_r.min.x + 48.0,
                                                        row_r.min.y + 22.0,
                                                    ),
                                                    Align2::LEFT_TOP,
                                                    format!(
                                                        "{}  •  {}",
                                                        truncate_chars(&item.thread_name, 22),
                                                        format_thread_time(item.ts_ms)
                                                    ),
                                                    egui::FontId::proportional(11.0),
                                                    p.text_muted,
                                                );
                                                if row_resp
                                                    .on_hover_cursor(CursorIcon::PointingHand)
                                                    .clicked()
                                                {
                                                    jump_thread = Some(item.thread_id.clone());
                                                }
                                                ui.add_space(2.0);
                                            }
                                        }
                                    },
                                );

                                // CỘT PHẢI: Top hội thoại sôi nổi + My Documents & Thiệp/Nhắc hẹn
                                settings_card(
                                    &mut cols[1],
                                    &p,
                                    "🏆 Top hội thoại sôi nổi nhất (bấm mở ngay)",
                                    |ui| {
                                        if self.dash_top_threads.is_empty() {
                                            ui.label(
                                                RichText::new("Chưa có dữ liệu thống kê hội thoại.")
                                                    .color(p.text_muted),
                                            );
                                        } else {
                                            let max_cnt = self
                                                .dash_top_threads
                                                .first()
                                                .map(|t| t.3.max(1))
                                                .unwrap_or(1);
                                            let bar_colors = [
                                                p.accent,
                                                Color32::from_rgb(59, 130, 246),
                                                Color32::from_rgb(139, 92, 246),
                                                Color32::from_rgb(236, 72, 153),
                                                Color32::from_rgb(245, 158, 11),
                                                Color32::from_rgb(16, 185, 129),
                                            ];
                                            for (idx, (tid, name, is_grp, cnt, _last_ts)) in
                                                self.dash_top_threads.iter().enumerate()
                                            {
                                                let ratio = (*cnt as f32 / max_cnt as f32)
                                                    .clamp(0.06, 1.0);
                                                let bar_col = bar_colors[idx % bar_colors.len()];
                                                let (row_rect, row_resp) = ui.allocate_exact_size(
                                                    Vec2::new(ui.available_width(), 42.0),
                                                    Sense::click(),
                                                );
                                                if row_resp.hovered() {
                                                    ui.painter().rect_filled(
                                                        row_rect,
                                                        CornerRadius::same(8),
                                                        p.sidebar_hover,
                                                    );
                                                }
                                                let painter = ui.painter();
                                                let tag = if *is_grp { "Nhóm" } else { "1-1" };
                                                let name_pos = Pos2::new(
                                                    row_rect.min.x + 8.0,
                                                    row_rect.min.y + 4.0,
                                                );
                                                paint_text_with_twemoji(
                                                    painter,
                                                    name_pos,
                                                    &truncate_chars(name, 28),
                                                    12.8,
                                                    p.text_primary,
                                                    row_rect.max.x - 108.0,
                                                    &self.emoji_textures,
                                                    &mut dash_emoji_reqs,
                                                );
                                                painter.text(
                                                    Pos2::new(
                                                        row_rect.max.x - 8.0,
                                                        row_rect.min.y + 5.0,
                                                    ),
                                                    Align2::RIGHT_TOP,
                                                    format!("{} tin • {tag}", format_vi_int(*cnt)),
                                                    egui::FontId::proportional(11.0),
                                                    p.text_secondary,
                                                );
                                                let track = Rect::from_min_max(
                                                    Pos2::new(
                                                        row_rect.min.x + 8.0,
                                                        row_rect.max.y - 11.0,
                                                    ),
                                                    Pos2::new(
                                                        row_rect.max.x - 8.0,
                                                        row_rect.max.y - 5.0,
                                                    ),
                                                );
                                                painter.rect_filled(
                                                    track,
                                                    CornerRadius::same(3),
                                                    p.input_bg,
                                                );
                                                let fill_w = (track.width() * ratio).max(8.0);
                                                painter.rect_filled(
                                                    Rect::from_min_size(
                                                        track.min,
                                                        Vec2::new(fill_w, track.height()),
                                                    ),
                                                    CornerRadius::same(3),
                                                    bar_col,
                                                );
                                                if row_resp
                                                    .on_hover_cursor(CursorIcon::PointingHand)
                                                    .clicked()
                                                {
                                                    jump_thread = Some(tid.clone());
                                                }
                                                ui.add_space(2.0);
                                            }
                                        }
                                    },
                                );

                                cols[1].add_space(12.0);

                                settings_card(
                                    &mut cols[1],
                                    &p,
                                    "📁 My Documents & Thiệp / Nhắc hẹn gần đây",
                                    |ui| {
                                        // Quick My Documents preview tile
                                        let (doc_r, doc_resp) = ui.allocate_exact_size(
                                            Vec2::new(ui.available_width(), 48.0),
                                            Sense::click(),
                                        );
                                        ui.painter().rect_filled(
                                            doc_r,
                                            CornerRadius::same(10),
                                            if doc_resp.hovered() {
                                                p.sidebar_hover
                                            } else {
                                                p.input_bg
                                            },
                                        );
                                        ui.painter().text(
                                            Pos2::new(doc_r.min.x + 12.0, doc_r.min.y + 7.0),
                                            Align2::LEFT_TOP,
                                            "📁 My Documents (Cloud của tôi)",
                                            egui::FontId::proportional(13.0),
                                            p.accent,
                                        );
                                        let doc_sub = match &my_docs_thread {
                                            Some(t) if !t.last_preview.trim().is_empty() => format!(
                                                "{}  •  {}",
                                                truncate_chars(&t.last_preview, 34),
                                                format_thread_time(t.last_ts_ms)
                                            ),
                                            _ => "Bấm để mở kho lưu trữ cá nhân trên Zalo".into(),
                                        };
                                        ui.painter().text(
                                            Pos2::new(doc_r.min.x + 12.0, doc_r.min.y + 26.0),
                                            Align2::LEFT_TOP,
                                            doc_sub,
                                            egui::FontId::proportional(11.5),
                                            p.text_secondary,
                                        );
                                        if doc_resp
                                            .on_hover_cursor(CursorIcon::PointingHand)
                                            .clicked()
                                        {
                                            open_my_docs = true;
                                        }

                                        if !self.dash_recent_ecards.is_empty() {
                                            ui.add_space(10.0);
                                            ui.label(
                                                RichText::new("🎁 Thiệp & Nhắc hẹn gần đây")
                                                    .small()
                                                    .strong()
                                                    .color(p.text_secondary),
                                            );
                                            ui.add_space(4.0);
                                            for ec in self.dash_recent_ecards.iter().take(3) {
                                                let first_line = ec
                                                    .content
                                                    .lines()
                                                    .next()
                                                    .unwrap_or(&ec.content);
                                                let (er, eresp) = ui.allocate_exact_size(
                                                    Vec2::new(ui.available_width(), 36.0),
                                                    Sense::click(),
                                                );
                                                if eresp.hovered() {
                                                    ui.painter().rect_filled(
                                                        er,
                                                        CornerRadius::same(7),
                                                        p.sidebar_hover,
                                                    );
                                                }
                                                ui.painter().text(
                                                    Pos2::new(er.min.x + 8.0, er.min.y + 4.0),
                                                    Align2::LEFT_TOP,
                                                    truncate_chars(first_line, 38),
                                                    egui::FontId::proportional(12.0),
                                                    p.text_primary,
                                                );
                                                ui.painter().text(
                                                    Pos2::new(er.min.x + 8.0, er.min.y + 20.0),
                                                    Align2::LEFT_TOP,
                                                    format!(
                                                        "{} • {}",
                                                        truncate_chars(&ec.thread_name, 24),
                                                        format_thread_time(ec.ts_ms)
                                                    ),
                                                    egui::FontId::proportional(10.5),
                                                    p.text_muted,
                                                );
                                                if eresp
                                                    .on_hover_cursor(CursorIcon::PointingHand)
                                                    .clicked()
                                                {
                                                    jump_thread = Some(ec.thread_id.clone());
                                                }
                                                ui.add_space(2.0);
                                            }
                                        }
                                    },
                                );
                            });

                            ui.add_space(22.0);
                        });
                    });
            });

        for (id, url) in dash_avatar_reqs {
            self.request_avatar_if_needed(&id, Some(&url));
        }
        for cp in dash_emoji_reqs {
            self.ensure_emoji_requested(&cp);
        }
        if let Some(tid) = mark_read_thread {
            let _ = self.worker.cmd_tx.send(UiCommand::MarkThreadRead(tid));
        }
        if let Some(mid) = unstar_msg_id {
            let _ = self.worker.cmd_tx.send(UiCommand::SetMessageStarred {
                msg_id: mid,
                starred: false,
            });
        }
        if open_my_docs {
            self.open_my_documents();
        } else if open_unread_tab {
            self.filter = ThreadFilter::Unread;
            self.tab = ActiveTab::Chat;
        } else if open_vault_tab {
            self.settings_tab = SettingsTab::CloudVault;
            self.tab = ActiveTab::VaultSettings;
        } else if let Some(tid) = jump_thread {
            self.tab = ActiveTab::Chat;
            self.select_thread(tid);
        }
    }

    fn render_contacts_view(&mut self, ctx: &egui::Context) {
        let p = self.palette;
        let my_docs_id = self.find_my_documents_id().unwrap_or_default();
        let source: &[ThreadRecord] = if !self.contacts.is_empty() {
            &self.contacts
        } else {
            &self.threads
        };

        let friend_count = source
            .iter()
            .filter(|t| !t.is_group && t.id != my_docs_id)
            .count();
        let group_count = source.iter().filter(|t| t.is_group).count();
        let bday_count = source
            .iter()
            .filter(|t| !t.is_group && !t.dob_md.is_empty())
            .count();

        let mut jump_thread: Option<String> = None;
        let mut avatar_reqs: Vec<(String, String)> = Vec::new();
        let mut emoji_reqs: Vec<String> = Vec::new();
        let mut trigger_sync = false;

        egui::CentralPanel::default()
            .frame(Frame::new().fill(p.chat_bg))
            .show(ctx, |ui| {
                // Header bar
                let hdr_frame = Frame::new()
                    .fill(p.surface_bg)
                    .stroke(Stroke::new(1.0_f32, p.border))
                    .inner_margin(Margin::symmetric(22, 14));
                egui::TopBottomPanel::top("contacts_header")
                    .frame(hdr_frame)
                    .show_inside(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new("👥 Danh bạ Zalo")
                                        .size(19.0)
                                        .strong()
                                        .color(p.text_primary),
                                );
                                ui.label(
                                    RichText::new(format!(
                                        "{} bạn bè  •  {} nhóm  •  {} có ngày sinh",
                                        format_vi_int(friend_count as i64),
                                        format_vi_int(group_count as i64),
                                        format_vi_int(bday_count as i64),
                                    ))
                                    .small()
                                    .color(p.text_muted),
                                );
                            });

                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let sync_btn = Button::new(
                                    RichText::new("↻ Đồng bộ danh bạ & Avatar")
                                        .color(Color32::WHITE)
                                        .strong(),
                                )
                                .fill(p.accent)
                                .corner_radius(CornerRadius::same(10))
                                .min_size(Vec2::new(190.0, 34.0));
                                if ui
                                    .add(sync_btn)
                                    .on_hover_text(
                                        "Đồng bộ lại toàn bộ bạn bè, nhóm & tự bù avatar còn thiếu",
                                    )
                                    .clicked()
                                {
                                    trigger_sync = true;
                                }
                            });
                        });

                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            // Sub-tab pills
                            for (st, lbl) in [
                                (
                                    ContactsSubTab::Friends,
                                    format!("👤 Bạn bè ({friend_count})"),
                                ),
                                (
                                    ContactsSubTab::Groups,
                                    format!("👥 Nhóm ({group_count})"),
                                ),
                                (
                                    ContactsSubTab::Birthdays,
                                    format!("🎂 Sinh nhật ({bday_count})"),
                                ),
                            ] {
                                let active = self.contacts_subtab == st;
                                let b = Button::new(RichText::new(lbl).size(12.5).color(
                                    if active {
                                        Color32::WHITE
                                    } else {
                                        p.text_primary
                                    },
                                ))
                                .fill(if active { p.accent } else { p.input_bg })
                                .corner_radius(CornerRadius::same(16));
                                if ui.add(b).clicked() {
                                    self.contacts_subtab = st;
                                }
                            }

                            ui.add_space(12.0);
                            Frame::new()
                                .fill(p.input_bg)
                                .corner_radius(CornerRadius::same(16))
                                .inner_margin(Margin::symmetric(12, 5))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.label(RichText::new("🔍").color(p.text_muted));
                                        ui.add(
                                            TextEdit::singleline(&mut self.contacts_search)
                                                .frame(false)
                                                .desired_width(240.0)
                                                .hint_text("Tìm trong toàn bộ danh bạ..."),
                                        );
                                        if !self.contacts_search.is_empty()
                                            && ui.small_button("✕").clicked()
                                        {
                                            self.contacts_search.clear();
                                        }
                                    });
                                });
                        });
                    });

                let folded_q = fold_vietnamese(self.contacts_search.trim());
                let today = Local::now().date_naive();

                enum ContactRow<'a> {
                    Header(String),
                    Friend(&'a ThreadRecord),
                    Group(&'a ThreadRecord),
                    Birthday(i64, &'a ThreadRecord),
                }

                let mut rows: Vec<ContactRow<'_>> = Vec::new();
                match self.contacts_subtab {
                    ContactsSubTab::Friends => {
                        let mut list: Vec<&ThreadRecord> = source
                            .iter()
                            .filter(|t| !t.is_group && t.id != my_docs_id)
                            .filter(|t| {
                                folded_q.is_empty()
                                    || fold_vietnamese(&t.name).contains(&folded_q)
                                    || t.id.contains(&folded_q)
                            })
                            .collect();
                        list.sort_by(|a, b| {
                            fold_vietnamese(&a.name).cmp(&fold_vietnamese(&b.name))
                        });
                        let mut cur_letter = String::new();
                        for t in list {
                            let first_ch = fold_vietnamese(&t.name)
                                .chars()
                                .find(|c| c.is_alphanumeric())
                                .map(|c| c.to_ascii_uppercase().to_string())
                                .unwrap_or_else(|| "#".into());
                            if first_ch != cur_letter {
                                cur_letter = first_ch.clone();
                                rows.push(ContactRow::Header(first_ch));
                            }
                            rows.push(ContactRow::Friend(t));
                        }
                    }
                    ContactsSubTab::Groups => {
                        let mut list: Vec<&ThreadRecord> = source
                            .iter()
                            .filter(|t| t.is_group)
                            .filter(|t| {
                                folded_q.is_empty() || fold_vietnamese(&t.name).contains(&folded_q)
                            })
                            .collect();
                        list.sort_by(|a, b| {
                            b.last_ts_ms.cmp(&a.last_ts_ms).then_with(|| {
                                fold_vietnamese(&a.name).cmp(&fold_vietnamese(&b.name))
                            })
                        });
                        for t in list {
                            rows.push(ContactRow::Group(t));
                        }
                    }
                    ContactsSubTab::Birthdays => {
                        let mut bdays: Vec<(i64, &ThreadRecord)> = source
                            .iter()
                            .filter(|t| !t.is_group && !t.dob_md.is_empty())
                            .filter(|t| {
                                folded_q.is_empty()
                                    || fold_vietnamese(&t.name).contains(&folded_q)
                                    || t.dob_md.contains(&folded_q)
                            })
                            .map(|t| (days_until_birthday_md(&t.dob_md, today), t))
                            .collect();
                        bdays.sort_by(|a, b| {
                            a.0.cmp(&b.0).then_with(|| {
                                fold_vietnamese(&a.1.name).cmp(&fold_vietnamese(&b.1.name))
                            })
                        });
                        for (days_left, t) in bdays {
                            rows.push(ContactRow::Birthday(days_left, t));
                        }
                    }
                }

                if rows.is_empty() {
                    ui.add_space(48.0);
                    ui.vertical_centered(|ui| {
                        let empty_msg = match self.contacts_subtab {
                            ContactsSubTab::Friends => "Không tìm thấy bạn bè nào phù hợp.",
                            ContactsSubTab::Groups => "Không tìm thấy nhóm nào phù hợp.",
                            ContactsSubTab::Birthdays => {
                                "Chưa có dữ liệu ngày sinh — bấm '↻ Đồng bộ danh bạ & Avatar' để nạp từ Zalo."
                            }
                        };
                        ui.label(RichText::new(empty_msg).color(p.text_muted));
                    });
                } else {
                    let row_h = 54.0;
                    egui::ScrollArea::vertical()
                        .id_salt(("contacts_list_scroll", self.contacts_subtab as u8))
                        .auto_shrink([false, false])
                        .show_rows(ui, row_h, rows.len(), |ui, row_range| {
                            ui.spacing_mut().item_spacing.y = 0.0;
                            let avail_w = ui.available_width();
                            let card_w = (avail_w - 40.0).clamp(480.0, 960.0).min(avail_w - 12.0);

                            for idx in row_range {
                                let (full_r, _) = ui.allocate_exact_size(
                                    Vec2::new(avail_w, row_h),
                                    Sense::hover(),
                                );
                                let r = Rect::from_center_size(
                                    full_r.center(),
                                    Vec2::new(card_w, row_h - 4.0),
                                );

                                match &rows[idx] {
                                    ContactRow::Header(letter) => {
                                        let pill = Rect::from_min_size(
                                            Pos2::new(r.min.x + 8.0, r.min.y + 16.0),
                                            Vec2::new(28.0, 22.0),
                                        );
                                        ui.painter().rect_filled(
                                            pill,
                                            CornerRadius::same(6),
                                            p.accent.gamma_multiply(0.16),
                                        );
                                        ui.painter().text(
                                            pill.center(),
                                            Align2::CENTER_CENTER,
                                            letter,
                                            egui::FontId::proportional(13.0),
                                            p.accent,
                                        );
                                        ui.painter().line_segment(
                                            [
                                                Pos2::new(pill.max.x + 10.0, pill.center().y),
                                                Pos2::new(r.max.x - 8.0, pill.center().y),
                                            ],
                                            Stroke::new(1.0_f32, p.border),
                                        );
                                    }
                                    ContactRow::Friend(t) => {
                                        if let Some(ref url) = t.avatar {
                                            avatar_reqs.push((t.id.clone(), url.clone()));
                                        }
                                        let resp = ui.interact(
                                            r,
                                            ui.id().with(("ct_friend", &t.id)),
                                            Sense::click(),
                                        );
                                        if resp.hovered() {
                                            ui.painter().rect_filled(
                                                r,
                                                CornerRadius::same(10),
                                                p.sidebar_hover,
                                            );
                                        }
                                        let ava_c = Pos2::new(r.min.x + 26.0, r.center().y);
                                        theme::draw_avatar(
                                            ui,
                                            ava_c,
                                            18.0,
                                            &t.id,
                                            &t.name,
                                            false,
                                            self.avatars.peek(&t.id),
                                            p.chat_bg,
                                        );
                                        paint_text_with_twemoji(
                                            ui.painter(),
                                            Pos2::new(r.min.x + 56.0, r.min.y + 8.0),
                                            &truncate_chars(&t.name, 44),
                                            14.0,
                                            p.text_primary,
                                            r.max.x - 140.0,
                                            &self.emoji_textures,
                                            &mut emoji_reqs,
                                        );
                                        let sub = if !t.dob_md.is_empty() {
                                            format!("🎂 Sinh nhật: {}", t.dob_md)
                                        } else if t.last_ts_ms > 0 {
                                            format!(
                                                "Tin cuối: {}",
                                                format_thread_time(t.last_ts_ms)
                                            )
                                        } else {
                                            "Bạn bè trên Zalo".into()
                                        };
                                        ui.painter().text(
                                            Pos2::new(r.min.x + 56.0, r.min.y + 28.0),
                                            Align2::LEFT_TOP,
                                            sub,
                                            egui::FontId::proportional(11.5),
                                            p.text_muted,
                                        );
                                        ui.painter().text(
                                            Pos2::new(r.max.x - 14.0, r.center().y),
                                            Align2::RIGHT_CENTER,
                                            "💬 Nhắn tin →",
                                            egui::FontId::proportional(12.0),
                                            if resp.hovered() {
                                                p.accent
                                            } else {
                                                p.text_secondary
                                            },
                                        );
                                        if resp
                                            .on_hover_cursor(CursorIcon::PointingHand)
                                            .clicked()
                                        {
                                            jump_thread = Some(t.id.clone());
                                        }
                                    }
                                    ContactRow::Group(t) => {
                                        if let Some(ref url) = t.avatar {
                                            avatar_reqs.push((t.id.clone(), url.clone()));
                                        }
                                        let resp = ui.interact(
                                            r,
                                            ui.id().with(("ct_group", &t.id)),
                                            Sense::click(),
                                        );
                                        if resp.hovered() {
                                            ui.painter().rect_filled(
                                                r,
                                                CornerRadius::same(10),
                                                p.sidebar_hover,
                                            );
                                        }
                                        let ava_c = Pos2::new(r.min.x + 26.0, r.center().y);
                                        theme::draw_avatar(
                                            ui,
                                            ava_c,
                                            18.5,
                                            &t.id,
                                            &t.name,
                                            true,
                                            self.avatars.peek(&t.id),
                                            p.chat_bg,
                                        );
                                        paint_text_with_twemoji(
                                            ui.painter(),
                                            Pos2::new(r.min.x + 56.0, r.min.y + 8.0),
                                            &truncate_chars(&t.name, 46),
                                            14.0,
                                            p.text_primary,
                                            r.max.x - 130.0,
                                            &self.emoji_textures,
                                            &mut emoji_reqs,
                                        );
                                        let prev = clean_preview_text(&t.last_preview, true);
                                        let sub = if prev.is_empty() {
                                            "Nhóm trò chuyện".into()
                                        } else {
                                            truncate_chars(&prev, 56)
                                        };
                                        ui.painter().text(
                                            Pos2::new(r.min.x + 56.0, r.min.y + 28.0),
                                            Align2::LEFT_TOP,
                                            sub,
                                            egui::FontId::proportional(11.5),
                                            p.text_muted,
                                        );
                                        ui.painter().text(
                                            Pos2::new(r.max.x - 14.0, r.center().y),
                                            Align2::RIGHT_CENTER,
                                            "💬 Mở nhóm →",
                                            egui::FontId::proportional(12.0),
                                            if resp.hovered() {
                                                p.accent
                                            } else {
                                                p.text_secondary
                                            },
                                        );
                                        if resp
                                            .on_hover_cursor(CursorIcon::PointingHand)
                                            .clicked()
                                        {
                                            jump_thread = Some(t.id.clone());
                                        }
                                    }
                                    ContactRow::Birthday(days_left, t) => {
                                        if let Some(ref url) = t.avatar {
                                            avatar_reqs.push((t.id.clone(), url.clone()));
                                        }
                                        let resp = ui.interact(
                                            r,
                                            ui.id().with(("ct_bday", &t.id)),
                                            Sense::click(),
                                        );
                                        if resp.hovered() {
                                            ui.painter().rect_filled(
                                                r,
                                                CornerRadius::same(10),
                                                p.sidebar_hover,
                                            );
                                        }
                                        let ava_c = Pos2::new(r.min.x + 26.0, r.center().y);
                                        theme::draw_avatar(
                                            ui,
                                            ava_c,
                                            18.0,
                                            &t.id,
                                            &t.name,
                                            false,
                                            self.avatars.peek(&t.id),
                                            p.chat_bg,
                                        );
                                        paint_text_with_twemoji(
                                            ui.painter(),
                                            Pos2::new(r.min.x + 56.0, r.min.y + 8.0),
                                            &truncate_chars(&t.name, 44),
                                            14.0,
                                            p.text_primary,
                                            r.max.x - 170.0,
                                            &self.emoji_textures,
                                            &mut emoji_reqs,
                                        );
                                        let (when_txt, when_col) = if *days_left == 0 {
                                            ("🎂 Hôm nay!".into(), Color32::from_rgb(236, 72, 153))
                                        } else if *days_left <= 7 {
                                            (
                                                format!("🎉 Còn {days_left} ngày ({})", t.dob_md),
                                                p.warn_amber,
                                            )
                                        } else {
                                            (
                                                format!("📅 {} (còn {days_left} ngày)", t.dob_md),
                                                p.text_muted,
                                            )
                                        };
                                        ui.painter().text(
                                            Pos2::new(r.min.x + 56.0, r.min.y + 28.0),
                                            Align2::LEFT_TOP,
                                            when_txt,
                                            egui::FontId::proportional(11.5),
                                            when_col,
                                        );
                                        ui.painter().text(
                                            Pos2::new(r.max.x - 14.0, r.center().y),
                                            Align2::RIGHT_CENTER,
                                            "🎁 Gửi lời chúc →",
                                            egui::FontId::proportional(12.0),
                                            if resp.hovered() {
                                                p.accent
                                            } else {
                                                p.text_secondary
                                            },
                                        );
                                        if resp
                                            .on_hover_cursor(CursorIcon::PointingHand)
                                            .clicked()
                                        {
                                            jump_thread = Some(t.id.clone());
                                        }
                                    }
                                }
                            }
                        });
                }
            });

        for (id, url) in avatar_reqs {
            self.request_avatar_if_needed(&id, Some(&url));
        }
        for cp in emoji_reqs {
            self.ensure_emoji_requested(&cp);
        }
        if trigger_sync {
            let _ = self.worker.cmd_tx.send(UiCommand::RefreshDirectory);
        }
        if let Some(tid) = jump_thread {
            self.tab = ActiveTab::Chat;
            self.select_thread(tid);
        }
    }

    fn render_quick_switcher_modal(&mut self, ctx: &egui::Context) {
        if !self.show_quick_switcher || !self.logged_in {
            return;
        }
        let p = self.palette;

        enum QsAction {
            OpenThread(String),
            OpenMyDocs,
            OpenDashboard,
            OpenContacts,
            OpenSettings,
            CycleTheme,
            RefreshDirectory,
        }

        struct QsItem {
            title: String,
            subtitle: String,
            badge: Option<String>,
            action: QsAction,
        }

        let q_folded = fold_vietnamese(self.quick_switcher_query.trim());
        let mut items: Vec<QsItem> = Vec::new();

        // 1. My Documents shortcut when empty query or matches English/Vietnamese alias
        let my_docs_id = self.find_my_documents_id();
        let my_docs_matches = q_folded.is_empty()
            || "my documents cloud cua toi luu tru tai lieu".contains(&q_folded)
            || q_folded.contains("document")
            || q_folded.contains("cloud");
        if my_docs_matches {
            items.push(QsItem {
                title: "📁 My Documents (Cloud của tôi)".into(),
                subtitle: "Kho lưu trữ cá nhân trên Zalo".into(),
                badge: Some("Lối tắt".into()),
                action: QsAction::OpenMyDocs,
            });
        }

        // 2. Matching threads & full contacts directory (unread prioritized when query is empty)
        let pool: &[ThreadRecord] = if !q_folded.is_empty() && !self.contacts.is_empty() {
            &self.contacts
        } else {
            &self.threads
        };
        let mut matched_threads: Vec<&ThreadRecord> = pool
            .iter()
            .filter(|t| {
                if my_docs_id.as_deref() == Some(t.id.as_str()) && my_docs_matches {
                    return false;
                }
                if q_folded.is_empty() {
                    true
                } else {
                    thread_matches_query(t, &self.send2me_id, &q_folded)
                }
            })
            .collect();
        if q_folded.is_empty() {
            matched_threads.sort_by(|a, b| {
                (b.unread_count > 0)
                    .cmp(&(a.unread_count > 0))
                    .then_with(|| b.last_ts_ms.cmp(&a.last_ts_ms))
            });
        }
        for t in matched_threads.into_iter().take(10) {
            let tag = if t.is_group { "Nhóm" } else { "Cá nhân" };
            let prev = clean_preview_text(&t.last_preview, t.is_group);
            items.push(QsItem {
                title: t.name.clone(),
                subtitle: if prev.is_empty() {
                    tag.into()
                } else {
                    format!("{tag} • {}", truncate_chars(&prev, 44))
                },
                badge: if t.unread_count > 0 {
                    Some(if t.unread_count > 99 {
                        "99+".into()
                    } else {
                        t.unread_count.to_string()
                    })
                } else {
                    None
                },
                action: QsAction::OpenThread(t.id.clone()),
            });
        }

        // 3. Quick navigation commands
        let commands = [
            (
                "🏠 Mở Dashboard cá nhân",
                "Tổng quan hoạt động & tin chưa đọc (Alt+1)",
                "dashboard bang dieu khien trang chu",
                QsAction::OpenDashboard,
            ),
            (
                "👥 Mở Danh bạ Zalo & Nhóm",
                "Duyệt bạn bè A-Z, Nhóm & Sinh nhật (Alt+3)",
                "danh ba contacts ban be nhom sinh nhat",
                QsAction::OpenContacts,
            ),
            (
                "⚙ Mở Kho E2EE & Cài đặt",
                "Giao diện, Sao lưu, Đồng bộ iPhone (Alt+4)",
                "cai dat settings kho e2ee vault",
                QsAction::OpenSettings,
            ),
            (
                "🎨 Đổi giao diện nhanh (Theme)",
                "Chuyển sang bảng màu tiếp theo",
                "doi giao dien theme mau sang toi dark light",
                QsAction::CycleTheme,
            ),
            (
                "↻ Đồng bộ lại danh bạ & nhóm",
                "Cập nhật bạn bè, nhóm & My Documents ở nền",
                "dong bo danh ba refresh sync",
                QsAction::RefreshDirectory,
            ),
        ];
        for (title, sub, keys, act) in commands {
            if q_folded.is_empty() || keys.contains(&q_folded) || fold_vietnamese(title).contains(&q_folded) {
                items.push(QsItem {
                    title: title.into(),
                    subtitle: sub.into(),
                    badge: Some("Lệnh".into()),
                    action: act,
                });
            }
        }

        if !items.is_empty() && self.quick_switcher_idx >= items.len() {
            self.quick_switcher_idx = items.len() - 1;
        }

        let nav_down = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::ArrowDown));
        let nav_up = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::ArrowUp));
        let nav_enter = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Enter));
        if !items.is_empty() {
            if nav_down {
                self.quick_switcher_idx = (self.quick_switcher_idx + 1) % items.len();
            } else if nav_up {
                self.quick_switcher_idx = if self.quick_switcher_idx == 0 {
                    items.len() - 1
                } else {
                    self.quick_switcher_idx - 1
                };
            }
        }

        let mut chosen_idx: Option<usize> = if nav_enter && !items.is_empty() {
            Some(self.quick_switcher_idx)
        } else {
            None
        };
        let mut close_modal = false;

        // Dim backdrop
        let screen = ctx.screen_rect();
        egui::Area::new(Id::new("qs_backdrop"))
            .fixed_pos(screen.min)
            .order(egui::Order::Middle)
            .show(ctx, |ui| {
                let resp = ui.allocate_response(screen.size(), Sense::click());
                ui.painter()
                    .rect_filled(screen, CornerRadius::ZERO, Color32::from_black_alpha(110));
                if resp.clicked() {
                    close_modal = true;
                }
            });

        egui::Window::new("quick_switcher_modal")
            .title_bar(false)
            .collapsible(false)
            .resizable(false)
            .order(egui::Order::Foreground)
            .anchor(Align2::CENTER_TOP, Vec2::new(0.0, 68.0))
            .default_width(490.0)
            .min_width(490.0)
            .max_width(490.0)
            .frame(
                Frame::new()
                    .fill(p.surface_bg)
                    .stroke(Stroke::new(1.2_f32, p.accent.gamma_multiply(0.55)))
                    .corner_radius(CornerRadius::same(14))
                    .inner_margin(Margin::same(14)),
            )
            .show(ctx, |ui| {
                Frame::new()
                    .fill(p.input_bg)
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("🔍").size(15.0).color(p.accent));
                            let resp = ui.add(
                                TextEdit::singleline(&mut self.quick_switcher_query)
                                    .id(Id::new("quick_switcher_input"))
                                    .frame(false)
                                    .desired_width(ui.available_width() - 48.0)
                                    .hint_text("Nhảy nhanh tới bạn bè, nhóm, My Documents hoặc lệnh..."),
                            );
                            if self.quick_switcher_just_opened {
                                resp.request_focus();
                                self.quick_switcher_just_opened = false;
                            }
                            if resp.changed() {
                                self.quick_switcher_idx = 0;
                            }
                            ui.label(RichText::new("Esc").small().color(p.text_muted));
                        });
                    });

                ui.add_space(8.0);
                egui::ScrollArea::vertical()
                    .max_height(340.0)
                    .show(ui, |ui| {
                        if items.is_empty() {
                            ui.add_space(16.0);
                            ui.vertical_centered(|ui| {
                                ui.label(
                                    RichText::new("Không tìm thấy hội thoại hay lệnh phù hợp.")
                                        .color(p.text_muted),
                                );
                            });
                            ui.add_space(16.0);
                        } else {
                            for (idx, item) in items.iter().enumerate() {
                                let selected = idx == self.quick_switcher_idx;
                                let (r, resp) = ui.allocate_exact_size(
                                    Vec2::new(ui.available_width(), 44.0),
                                    Sense::click(),
                                );
                                let bg = if selected {
                                    p.sidebar_selected
                                } else if resp.hovered() {
                                    p.sidebar_hover
                                } else {
                                    Color32::TRANSPARENT
                                };
                                ui.painter().rect_filled(r, CornerRadius::same(8), bg);
                                ui.painter().text(
                                    Pos2::new(r.min.x + 10.0, r.min.y + 6.0),
                                    Align2::LEFT_TOP,
                                    truncate_chars(&item.title, 44),
                                    egui::FontId::proportional(13.5),
                                    p.text_primary,
                                );
                                ui.painter().text(
                                    Pos2::new(r.min.x + 10.0, r.min.y + 24.0),
                                    Align2::LEFT_TOP,
                                    truncate_chars(&item.subtitle, 56),
                                    egui::FontId::proportional(11.0),
                                    p.text_muted,
                                );
                                if let Some(ref b) = item.badge {
                                    let bw = (b.len() as f32 * 6.5 + 14.0).max(24.0);
                                    let br = Rect::from_center_size(
                                        Pos2::new(r.max.x - bw * 0.5 - 8.0, r.center().y),
                                        Vec2::new(bw, 19.0),
                                    );
                                    let is_num = b.chars().next().is_some_and(|c| c.is_ascii_digit());
                                    ui.painter().rect_filled(
                                        br,
                                        CornerRadius::same(9),
                                        if is_num { p.badge_red } else { p.input_bg },
                                    );
                                    ui.painter().text(
                                        br.center(),
                                        Align2::CENTER_CENTER,
                                        b,
                                        egui::FontId::proportional(10.5),
                                        if is_num { Color32::WHITE } else { p.text_secondary },
                                    );
                                }
                                if resp.hovered() {
                                    self.quick_switcher_idx = idx;
                                }
                                if resp.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                                    chosen_idx = Some(idx);
                                }
                                ui.add_space(2.0);
                            }
                        }
                    });
                ui.add_space(4.0);
                ui.label(
                    RichText::new("↑↓ Chọn  •  Enter Mở  •  Alt+1/2/3 Đổi tab  •  Ctrl+B Thu gọn sidebar  •  Ctrl+F Tìm trong chat")
                        .small()
                        .color(p.text_muted),
                );
            });

        if close_modal {
            self.show_quick_switcher = false;
        } else if let Some(idx) = chosen_idx {
            self.show_quick_switcher = false;
            if let Some(item) = items.into_iter().nth(idx) {
                match item.action {
                    QsAction::OpenThread(tid) => {
                        self.tab = ActiveTab::Chat;
                        self.select_thread(tid);
                    }
                    QsAction::OpenMyDocs => self.open_my_documents(),
                    QsAction::OpenDashboard => self.open_dashboard(),
                    QsAction::OpenContacts => self.open_contacts(),
                    QsAction::OpenSettings => self.tab = ActiveTab::VaultSettings,
                    QsAction::CycleTheme => {
                        let next = self.current_theme_preset().next();
                        self.set_theme_preset(ctx, next);
                        let _ = self
                            .worker
                            .cmd_tx
                            .send(UiCommand::SaveConfig(Box::new(self.config.clone())));
                    }
                    QsAction::RefreshDirectory => {
                        let _ = self.worker.cmd_tx.send(UiCommand::RefreshDirectory);
                    }
                }
            }
        }
    }

    fn render_update_banner(&mut self, ctx: &egui::Context) {
        let Some(info) = self.available_update.clone() else {
            return;
        };
        if self.update_banner_dismissed {
            return;
        }
        let p = self.palette;
        let banner_frame = Frame::new()
            .fill(if p.dark {
                Color32::from_rgb(24, 52, 42)
            } else {
                Color32::from_rgb(232, 248, 238)
            })
            .stroke(Stroke::new(1.0_f32, p.online_green))
            .inner_margin(Margin::symmetric(14, 7));

        egui::TopBottomPanel::top("global_update_banner")
            .frame(banner_frame)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "🎉 Có phiên bản mới ZaloBT v{} (hiện tại v{})!",
                            info.version,
                            updater::CURRENT_VERSION
                        ))
                        .strong()
                        .color(p.text_primary),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.small_button("Để sau").clicked() {
                            self.update_banner_dismissed = true;
                        }
                        let btn = Button::new(
                            RichText::new(if self.update_busy {
                                "⏳ Đang tải & xác thực..."
                            } else {
                                "⬇ Cập nhật ngay (SHA-256)"
                            })
                            .color(Color32::WHITE)
                            .strong(),
                        )
                        .fill(p.accent);
                        if ui.add_enabled(!self.update_busy, btn).clicked() {
                            self.update_busy = true;
                            self.update_status = format!(
                                "Đang tải v{} và kiểm tra chữ ký SHA-256...",
                                info.version
                            );
                            let _ = self.worker.cmd_tx.send(UiCommand::InstallUpdate(info));
                        }
                    });
                });
            });
    }
    fn ensure_wallpaper_synced(&mut self, ctx: &egui::Context) {
        if let Some((fname, blur_tenths, due)) = self.wallpaper_pending_reload.clone() {
            if Instant::now() >= due {
                self.wallpaper_pending_reload = None;
                if !fname.is_empty()
                    && self.wallpaper_loaded_key.as_ref() != Some(&(fname.clone(), blur_tenths))
                {
                    self.wallpaper_busy = true;
                    let _ = self.worker.cmd_tx.send(UiCommand::ReloadWallpaper {
                        filename: fname,
                        blur: blur_tenths as f32 / 10.0,
                    });
                }
            } else {
                ctx.request_repaint_after(Duration::from_millis(60));
            }
        }
    }

    fn pick_wallpaper_dialog(&mut self) {
        if let Some(source_path) = rfd::FileDialog::new()
            .set_title("Chọn ảnh nền (tự động thu gọn & nén WebP siêu nhẹ)")
            .add_filter("Ảnh nền", &["png", "jpg", "jpeg", "webp", "gif", "bmp"])
            .pick_file()
        {
            self.wallpaper_busy = true;
            self.wallpaper_status = Some("⏳ Đang thu gọn & nén ảnh nền sang WebP...".into());
            let _ = self.worker.cmd_tx.send(UiCommand::ImportWallpaper {
                source_path,
                blur: self.config.desktop.wallpaper_blur,
            });
        }
    }

    fn clear_wallpaper(&mut self) {
        let old = self.config.desktop.wallpaper_file.clone();
        self.config.desktop.wallpaper_file.clear();
        self.wallpaper_tex = None;
        self.wallpaper_ambient_tex = None;
        self.wallpaper_info = None;
        self.wallpaper_loaded_key = None;
        self.wallpaper_pending_reload = None;
        self.wallpaper_status = Some("Đã gỡ ảnh nền tùy chỉnh.".into());
        if !old.is_empty() {
            let _ = self
                .worker
                .cmd_tx
                .send(UiCommand::ClearWallpaper { filename: old });
        }
        let _ = self
            .worker
            .cmd_tx
            .send(UiCommand::SaveConfig(Box::new(self.config.clone())));
    }

    fn schedule_wallpaper_blur_reload(&mut self, immediate: bool) {
        let fname = self.config.desktop.wallpaper_file.trim().to_string();
        if fname.is_empty() {
            return;
        }
        let blur = self.config.desktop.wallpaper_blur.clamp(0.0, 16.0);
        let blur_tenths = (blur * 10.0).round() as i32;
        if self.wallpaper_loaded_key.as_ref() == Some(&(fname.clone(), blur_tenths)) {
            self.wallpaper_pending_reload = None;
            return;
        }
        if immediate {
            self.wallpaper_pending_reload = None;
            self.wallpaper_busy = true;
            let _ = self
                .worker
                .cmd_tx
                .send(UiCommand::ReloadWallpaper { filename: fname, blur });
        } else {
            self.wallpaper_pending_reload =
                Some((fname, blur_tenths, Instant::now() + Duration::from_millis(120)));
        }
    }

    fn render_wallpaper_controls(&mut self, ui: &mut egui::Ui, _ctx: &egui::Context, compact: bool) {
        let p = self.palette;
        let has_wp = !self.config.desktop.wallpaper_file.trim().is_empty();
        let mut config_dirty = false;

        ui.horizontal(|ui| {
            // Live aspect-fill + theme-veil mini preview
            let prev_size = if compact {
                Vec2::new(88.0, 54.0)
            } else {
                Vec2::new(112.0, 66.0)
            };
            let (prev_rect, _) = ui.allocate_exact_size(prev_size, Sense::hover());
            let pt = ui.painter();
            pt.rect_filled(prev_rect, CornerRadius::same(8), p.chat_bg);
            if let Some(ref tex) = self.wallpaper_tex {
                let clipped = pt.with_clip_rect(prev_rect);
                wallpaper::paint_wallpaper(
                    &clipped,
                    prev_rect,
                    tex,
                    self.wallpaper_ambient_tex.as_ref(),
                    &p,
                    self.config.desktop.wallpaper_fit,
                    self.config.desktop.wallpaper_position,
                    self.config.desktop.wallpaper_opacity,
                );
            } else {
                pt.text(
                    prev_rect.center(),
                    Align2::CENTER_CENTER,
                    if self.wallpaper_busy { "⏳" } else { "🖼" },
                    egui::FontId::proportional(20.0),
                    p.text_muted,
                );
            }
            pt.rect_stroke(
                prev_rect,
                CornerRadius::same(8),
                Stroke::new(1.0_f32, p.border),
                egui::StrokeKind::Inside,
            );

            ui.add_space(6.0);
            ui.vertical(|ui| {
                ui.horizontal_wrapped(|ui| {
                    let pick_label = if self.wallpaper_busy {
                        "⏳ Đang xử lý..."
                    } else if has_wp {
                        "📂 Đổi ảnh nền..."
                    } else {
                        "📂 Chọn ảnh từ máy..."
                    };
                    let pick_btn = Button::new(RichText::new(pick_label).color(Color32::WHITE).strong())
                        .fill(p.accent)
                        .corner_radius(CornerRadius::same(8));
                    if ui.add_enabled(!self.wallpaper_busy, pick_btn).clicked() {
                        self.pick_wallpaper_dialog();
                    }
                    if has_wp {
                        let clear_btn = Button::new(RichText::new("🗑 Xóa").color(p.text_primary))
                            .fill(p.input_bg)
                            .stroke(Stroke::new(1.0_f32, p.border))
                            .corner_radius(CornerRadius::same(8));
                        if ui.add_enabled(!self.wallpaper_busy, clear_btn).clicked() {
                            self.clear_wallpaper();
                        }
                    }
                });
                ui.add_space(3.0);
                if let Some((w, h, bytes)) = self.wallpaper_info {
                    ui.label(
                        RichText::new(format!(
                            "✓ Đã nén siêu nhẹ: {w}×{h} • {} WebP",
                            wallpaper::format_compact_bytes(bytes)
                        ))
                        .small()
                        .color(p.online_green),
                    );
                } else if !has_wp {
                    ui.label(
                        RichText::new("Chưa có ảnh nền. Hỗ trợ JPG, PNG, WebP, GIF.")
                            .small()
                            .color(p.text_muted),
                    );
                }
                if let Some(ref st) = self.wallpaper_status {
                    ui.label(
                        RichText::new(st)
                            .small()
                            .color(if st.starts_with('⚠') {
                                p.badge_red
                            } else {
                                p.text_secondary
                            }),
                    );
                }
            });
        });

        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            if ui
                .checkbox(
                    &mut self.config.desktop.wallpaper_on_dashboard,
                    "Hiện ở Dashboard",
                )
                .changed()
            {
                config_dirty = true;
            }
            ui.add_space(8.0);
            if ui
                .checkbox(
                    &mut self.config.desktop.wallpaper_on_chat,
                    "Hiện ở Cửa sổ Chat",
                )
                .changed()
            {
                config_dirty = true;
            }
        });

        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Khung ảnh:").small().color(p.text_secondary));
            for (fit_mode, label, tip) in [
                (
                    WallpaperFit::Contain,
                    "🖼 Toàn ảnh (không cắt)",
                    "Hiện trọn vẹn 100% ảnh gốc + nền mờ hòa sắc 2 bên (chuẩn cho ảnh dọc / chân dung)",
                ),
                (
                    WallpaperFit::Cover,
                    "⛶ Phủ kín khung",
                    "Phủ kín toàn màn hình, có thể kéo thanh Căn khung bên dưới để không cắt mất mặt",
                ),
            ] {
                let active = self.config.desktop.wallpaper_fit == fit_mode;
                let btn = Button::new(RichText::new(label).small().color(if active {
                    Color32::WHITE
                } else {
                    p.text_primary
                }))
                .fill(if active { p.accent } else { p.input_bg })
                .corner_radius(CornerRadius::same(14));
                if ui.add(btn).on_hover_text(tip).clicked() {
                    self.config.desktop.wallpaper_fit = fit_mode;
                    // Smart default position when switching fit mode
                    if fit_mode == WallpaperFit::Cover
                        && (self.config.desktop.wallpaper_position - 0.5).abs() < 0.02
                    {
                        self.config.desktop.wallpaper_position = 0.22;
                    } else if fit_mode == WallpaperFit::Contain {
                        self.config.desktop.wallpaper_position = 0.5;
                    }
                    config_dirty = true;
                }
            }
        });

        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            let is_contain = self.config.desktop.wallpaper_fit == WallpaperFit::Contain;
            ui.label(
                RichText::new(if is_contain { "Vị trí:" } else { "Căn khung:" })
                    .small()
                    .color(p.text_secondary),
            );
            let stops: &[(&str, f32)] = if is_contain {
                &[("⬅ Trái", 0.0), ("⬛ Giữa", 0.5), ("➡ Phải", 1.0)]
            } else {
                &[("⬆ Trên (mặt)", 0.20), ("⬛ Giữa", 0.50), ("⬇ Dưới", 0.80)]
            };
            for &(lbl, pos_val) in stops {
                let active = (self.config.desktop.wallpaper_position - pos_val).abs() < 0.06;
                let btn = Button::new(RichText::new(lbl).small().color(if active {
                    Color32::WHITE
                } else {
                    p.text_primary
                }))
                .fill(if active { p.accent } else { p.input_bg })
                .corner_radius(CornerRadius::same(12));
                if ui.add(btn).clicked() {
                    self.config.desktop.wallpaper_position = pos_val;
                    config_dirty = true;
                }
            }
            let pos_resp = ui.add(
                egui::Slider::new(&mut self.config.desktop.wallpaper_position, 0.0..=1.0)
                    .step_by(0.05)
                    .custom_formatter(|v, _| format!("{}%", (v * 100.0).round() as i32)),
            );
            if pos_resp.drag_stopped() || (pos_resp.changed() && !pos_resp.dragged()) {
                config_dirty = true;
            }
        });

        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Kiểu nhanh:").small().color(p.text_secondary));
            for (label, blur_val, op_val, card_a) in [
                ("✨ Chuẩn đẹp", 3.0_f32, 0.42_f32, 0.58_f32),
                ("☁ Mờ ảo nhẹ", 7.5_f32, 0.30_f32, 0.65_f32),
                ("🖼 Xem rõ ảnh", 0.5_f32, 0.64_f32, 0.42_f32),
            ] {
                let active = (self.config.desktop.wallpaper_blur - blur_val).abs() < 0.4
                    && (self.config.desktop.wallpaper_opacity - op_val).abs() < 0.04;
                let btn = Button::new(RichText::new(label).small().color(if active {
                    Color32::WHITE
                } else {
                    p.text_primary
                }))
                .fill(if active { p.accent } else { p.input_bg })
                .corner_radius(CornerRadius::same(14));
                if ui.add(btn).clicked() {
                    self.config.desktop.wallpaper_blur = blur_val;
                    self.config.desktop.wallpaper_opacity = op_val;
                    self.config.desktop.wallpaper_card_alpha = card_a;
                    self.schedule_wallpaper_blur_reload(true);
                    config_dirty = true;
                }
            }
        });

        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Độ mờ (Blur):").small());
            let blur_resp = ui.add(
                egui::Slider::new(&mut self.config.desktop.wallpaper_blur, 0.0..=12.0)
                    .step_by(0.5)
                    .fixed_decimals(1),
            );
            if blur_resp.changed() {
                self.schedule_wallpaper_blur_reload(false);
            }
            if blur_resp.drag_stopped() || (blur_resp.changed() && !blur_resp.dragged()) {
                self.schedule_wallpaper_blur_reload(true);
                config_dirty = true;
            }
        });
        ui.horizontal(|ui| {
            ui.label(RichText::new("Độ rõ ảnh nền:").small());
            let op_resp = ui.add(
                egui::Slider::new(&mut self.config.desktop.wallpaper_opacity, 0.10..=0.90)
                    .step_by(0.02)
                    .custom_formatter(|v, _| format!("{}%", (v * 100.0).round() as i32)),
            );
            if op_resp.drag_stopped() || (op_resp.changed() && !op_resp.dragged()) {
                config_dirty = true;
            }
        });
        ui.horizontal(|ui| {
            ui.label(RichText::new("Độ đục thẻ Dashboard:").small());
            let card_resp = ui
                .add(
                    egui::Slider::new(&mut self.config.desktop.wallpaper_card_alpha, 0.25..=0.95)
                        .step_by(0.02)
                        .custom_formatter(|v, _| format!("{}%", (v * 100.0).round() as i32)),
                )
                .on_hover_text(
                    "Kéo sang trái để các thẻ Dashboard trong suốt như kính mờ, nhìn rõ ảnh nền phía sau",
                );
            if card_resp.drag_stopped() || (card_resp.changed() && !card_resp.dragged()) {
                config_dirty = true;
            }
        });

        ui.add_space(4.0);
        ui.label(
            RichText::new(
                "Tự động thu gọn tối đa 1280px & nén WebP (~40–120 KB), làm mờ sẵn 1 lần và phủ lớp dịu theo giao diện nên luôn dễ đọc & 0% CPU khi đứng yên.",
            )
            .small()
            .color(p.text_muted),
        );

        if config_dirty {
            let _ = self
                .worker
                .cmd_tx
                .send(UiCommand::SaveConfig(Box::new(self.config.clone())));
        }
    }

    fn render_wallpaper_popover(&mut self, ctx: &egui::Context) {
        if !self.show_wallpaper_popover {
            return;
        }
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.show_wallpaper_popover = false;
            return;
        }
        let mut open = self.show_wallpaper_popover;
        egui::Window::new("🖼 Ảnh nền mờ nhẹ")
            .id(Id::new("zalobt_wallpaper_popover"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::RIGHT_TOP, Vec2::new(-18.0, 56.0))
            .default_width(410.0)
            .show(ctx, |ui| {
                ui.set_width(390.0);
                self.render_wallpaper_controls(ui, ctx, true);
            });
        self.show_wallpaper_popover = open;
    }
}

impl eframe::App for ZaloApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain_events(ctx);
        self.ensure_wallpaper_synced(ctx);
        let now = Instant::now();
        self.typing_peers.retain(|_, (_, exp)| *exp > now);
        if !self.typing_peers.is_empty() {
            ctx.request_repaint_after(Duration::from_millis(450));
        }
        self.ensure_theme(ctx);
        self.handle_global_shortcuts(ctx);
        self.handle_close_to_tray(ctx);
        self.render_nav_rail(ctx);
        self.render_update_banner(ctx);

        match self.tab {
            ActiveTab::Dashboard => {
                if self.logged_in {
                    self.render_dashboard_view(ctx);
                } else {
                    self.render_login_screen(ctx);
                }
            }
            ActiveTab::Chat => {
                if self.logged_in {
                    self.render_chat_view(ctx);
                    self.render_emoji_sticker_popover(ctx);
                    self.render_msg_context_menu(ctx);
                    self.render_lightbox(ctx);
                    self.render_forward_modal(ctx);
                    self.render_create_poll_modal(ctx);
                } else {
                    self.render_login_screen(ctx);
                }
            }
            ActiveTab::Contacts => {
                if self.logged_in {
                    self.render_contacts_view(ctx);
                } else {
                    self.render_login_screen(ctx);
                }
            }
            ActiveTab::VaultSettings => self.render_vault_settings_view(ctx),
        }
        self.render_wallpaper_popover(ctx);
        self.render_quick_switcher_modal(ctx);

        // Flush deferred @mention clicks (jump to 1-1 chat or open Contacts search)
        if let Some(uid) = self.pending_jump_thread.take() {
            self.tab = ActiveTab::Chat;
            self.select_thread(uid);
        } else if let Some(query) = self.pending_open_contact_search.take() {
            self.contacts_subtab = ContactsSubTab::Friends;
            self.contacts_search = query;
            self.open_contacts();
        }
    }
}

fn session_expired_reason_vi(code: i64) -> String {
    match code {
        3000 => "Tài khoản vừa đăng nhập trên trình duyệt Web hoặc thiết bị khác — phiên ZaloBT đã bị ngắt. Lịch sử tin nhắn vẫn được giữ nguyên.".into(),
        3003 => "Phiên đăng nhập Zalo đã bị thu hồi từ thiết bị khác. Hãy quét lại mã QR để kết nối tiếp.".into(),
        _ => format!(
            "Phiên Zalo đã hết hạn hoặc bị đăng xuất (mã {code}). Hãy bấm 'Đăng nhập lại bằng QR' để kết nối lại (lịch sử tin nhắn vẫn giữ nguyên)."
        ),
    }
}

fn attach_thread_context_menu(
    resp: &egui::Response,
    thread: &ThreadRecord,
    cmds: &mut Vec<UiCommand>,
) {
    resp.context_menu(|ui| {
        let pin_label = if thread.is_pinned {
            "📌 Bỏ ghim hội thoại"
        } else {
            "📌 Ghim lên đầu"
        };
        if ui.button(pin_label).clicked() {
            cmds.push(UiCommand::SetThreadPinned {
                thread_id: thread.id.clone(),
                pinned: !thread.is_pinned,
            });
            ui.close_menu();
        }
        let mute_label = if thread.is_muted {
            "🔔 Bật lại thông báo"
        } else {
            "🔕 Tắt thông báo hội thoại này"
        };
        if ui.button(mute_label).clicked() {
            cmds.push(UiCommand::SetThreadMuted {
                thread_id: thread.id.clone(),
                muted: !thread.is_muted,
            });
            ui.close_menu();
        }
        if thread.unread_count > 0 {
            if ui.button("✓ Đánh dấu đã đọc").clicked() {
                cmds.push(UiCommand::MarkThreadRead(thread.id.clone()));
                ui.close_menu();
            }
        } else if ui.button("🔵 Đánh dấu chưa đọc").clicked() {
            cmds.push(UiCommand::MarkThreadUnread(thread.id.clone()));
            ui.close_menu();
        }
        ui.separator();
        if ui.button("📱 Đồng bộ hội thoại này từ iPhone").clicked() {
            cmds.push(UiCommand::StartSingleThreadPhoneSync {
                thread_id: thread.id.clone(),
                is_group: thread.is_group,
                name: thread.name.clone(),
            });
            ui.close_menu();
        }
    });
}

fn split_quote_header(text: &str) -> Option<(&str, &str, &str)> {
    let rest = text.strip_prefix("↪ ")?;
    let (first_line, body) = rest.split_once('\n')?;
    let (sender, quoted_raw) = first_line.split_once(": ")?;
    let quoted = quoted_raw.trim_matches('"');
    Some((sender.trim(), quoted, body))
}

fn clean_http_url(token: &str) -> Option<String> {
    let trimmed = token.trim_matches(|c: char| matches!(c, '(' | ')' | '[' | ']' | '"' | '\'' | ',' | ';'));
    if (trimmed.starts_with("https://") || trimmed.starts_with("http://")) && trimmed.len() > 10 {
        Some(trimmed.to_string())
    } else {
        None
    }
}

fn extract_urls(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for token in text.split_whitespace() {
        if let Some(url) = clean_http_url(token) {
            if !out.contains(&url) {
                out.push(url);
            }
        }
    }
    out
}

fn center_crop_square_uv(size: Vec2) -> Rect {
    if size.x <= 0.0 || size.y <= 0.0 {
        return Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1.0, 1.0));
    }
    if size.x > size.y {
        let ratio = size.y / size.x;
        let margin = (1.0 - ratio) * 0.5;
        Rect::from_min_max(Pos2::new(margin, 0.0), Pos2::new(1.0 - margin, 1.0))
    } else if size.y > size.x {
        let ratio = size.x / size.y;
        let margin = (1.0 - ratio) * 0.5;
        Rect::from_min_max(Pos2::new(0.0, margin), Pos2::new(1.0, 1.0 - margin))
    } else {
        Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1.0, 1.0))
    }
}

fn group_messages_with_albums(msgs: &[MessageRecord]) -> Vec<ChatDisplayGroup> {
    let mut out = Vec::with_capacity(msgs.len());
    let mut i = 0usize;
    while i < msgs.len() {
        let m = &msgs[i];
        let eligible = is_photo_msg(m)
            && !m.is_recalled
            && !m.content.starts_with("↪ ")
            && (m.media_url.is_some() || m.media_thumb_url.is_some() || m.thumb_hash.is_some());
        if !eligible {
            out.push(ChatDisplayGroup::Single(i));
            i += 1;
            continue;
        }
        let mut run = vec![i];
        let first_day = Local
            .timestamp_millis_opt(m.ts_ms)
            .single()
            .map(|dt| (dt.year(), dt.month(), dt.day()));
        let mut prev_ts = m.ts_ms;
        let mut j = i + 1;
        while j < msgs.len() && run.len() < 12 {
            let next = &msgs[j];
            let next_eligible = is_photo_msg(next)
                && !next.is_recalled
                && !next.content.starts_with("↪ ")
                && next.sender_id == m.sender_id
                && next.is_self == m.is_self
                && (next.media_url.is_some()
                    || next.media_thumb_url.is_some()
                    || next.thumb_hash.is_some())
                && (next.ts_ms - prev_ts).abs() <= 120_000;
            if !next_eligible {
                break;
            }
            let next_day = Local
                .timestamp_millis_opt(next.ts_ms)
                .single()
                .map(|dt| (dt.year(), dt.month(), dt.day()));
            if next_day != first_day {
                break;
            }
            run.push(j);
            prev_ts = next.ts_ms;
            j += 1;
        }
        if run.len() >= 2 {
            out.push(ChatDisplayGroup::Album(run));
        } else {
            out.push(ChatDisplayGroup::Single(i));
        }
        i = j;
    }
    out
}

fn album_grid_layout(count: usize) -> (usize, f32) {
    match count {
        2 => (2, 162.0),
        4 => (2, 154.0),
        _ => (3, 112.0),
    }
}

fn album_grid_exact_width(count: usize) -> f32 {
    let (cols, tile_sz) = album_grid_layout(count);
    let shown_cols = count.min(cols).max(1) as f32;
    let gap = 4.0_f32;
    shown_cols * tile_sz + (shown_cols - 1.0) * gap
}

fn is_photo_msg(msg: &MessageRecord) -> bool {
    matches!(msg.msg_type.as_str(), "chat.photo" | "chat.gif" | "chat.doodle")
        || msg.msg_type.contains("photo")
}

fn is_file_msg(msg: &MessageRecord) -> bool {
    msg.msg_type == "share.file"
        || msg.msg_type.contains("file")
        || msg.msg_type == "chat.video.msg"
        || msg.msg_type == "chat.voice"
}

#[allow(clippy::too_many_arguments)]
fn paint_text_with_twemoji(
    painter: &egui::Painter,
    pos: Pos2,
    text: &str,
    font_size: f32,
    color: Color32,
    max_x: f32,
    emoji_textures: &HashMap<String, TextureHandle>,
    emoji_reqs: &mut Vec<String>,
) {
    let font_id = egui::FontId::proportional(font_size);
    let mut cur_x = pos.x;
    let img_sz = (font_size * 1.08).clamp(12.0, 18.0);
    let uv = Rect::from_min_max(Pos2::new(0.0, 0.0), Pos2::new(1.0, 1.0));
    for seg in emoji::split_text_and_emojis(text) {
        if cur_x >= max_x {
            break;
        }
        match seg {
            TextSegment::Text(t) => {
                if t.is_empty() {
                    continue;
                }
                let galley = painter.layout_no_wrap(t.to_string(), font_id.clone(), color);
                let w = galley.size().x;
                painter.galley(Pos2::new(cur_x, pos.y), galley, color);
                cur_x += w;
            }
            TextSegment::Emoji { raw, codepoint } => {
                if let Some(tex) = emoji_textures.get(&codepoint) {
                    let y_off = (font_size - img_sz) * 0.5 + 1.0;
                    let rect = Rect::from_min_size(
                        Pos2::new(cur_x + 1.0, pos.y + y_off),
                        Vec2::splat(img_sz),
                    );
                    painter.image(tex.id(), rect, uv, Color32::WHITE);
                    cur_x += img_sz + 2.5;
                } else {
                    emoji_reqs.push(codepoint);
                    let galley = painter.layout_no_wrap(raw.to_string(), font_id.clone(), color);
                    let w = galley.size().x;
                    painter.galley(Pos2::new(cur_x, pos.y), galley, color);
                    cur_x += w;
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum MentionPiece {
    Plain(String),
    Mention {
        display: String,
        target_id: Option<String>,
        is_all: bool,
    },
}

/// Split a text chunk into plain segments and clickable `@mention` tags.
/// Ignores email addresses (e.g. `user@domain.com`), matches `@All` / `@Tất cả`,
/// matches multi-word contact names from `known_contacts` (`(uid, name, folded_name)`),
/// and falls back cleanly to single/two-word capitalized `@Tag` tokens.
fn split_text_and_mentions(
    input: &str,
    known_contacts: &[(String, String, String)],
) -> Vec<MentionPiece> {
    let mut out = Vec::new();
    let mut cursor = 0usize;

    while let Some(rel_at) = input[cursor..].find('@') {
        let at_idx = cursor + rel_at;
        // Skip email addresses: char immediately before `@` must be start-of-string or non-alphanumeric
        let preceded_by_word = input[..at_idx]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || c == '.' || c == '_' || c == '-');
        if preceded_by_word {
            let next_start = at_idx + 1;
            if let Some(MentionPiece::Plain(ref mut prev)) = out.last_mut() {
                prev.push_str(&input[cursor..next_start]);
            } else {
                out.push(MentionPiece::Plain(input[cursor..next_start].to_string()));
            }
            cursor = next_start;
            continue;
        }

        let after_at = &input[at_idx + 1..];
        if after_at.is_empty() || after_at.starts_with(char::is_whitespace) {
            let next_start = at_idx + 1;
            if let Some(MentionPiece::Plain(ref mut prev)) = out.last_mut() {
                prev.push_str(&input[cursor..next_start]);
            } else {
                out.push(MentionPiece::Plain(input[cursor..next_start].to_string()));
            }
            cursor = next_start;
            continue;
        }

        if at_idx > cursor {
            if let Some(MentionPiece::Plain(ref mut prev)) = out.last_mut() {
                prev.push_str(&input[cursor..at_idx]);
            } else {
                out.push(MentionPiece::Plain(input[cursor..at_idx].to_string()));
            }
        }

        // Helper: check if `rest` starts with `candidate_folded` (accent/case insensitive) at a word boundary
        let match_prefix_len = |rest: &str, target_folded: &str| -> Option<usize> {
            if target_folded.is_empty() {
                return None;
            }
            // Walk character-by-character building folded prefix until length matches
            let mut acc_folded = String::new();
            for (b_idx, ch) in rest.char_indices() {
                acc_folded.push_str(&fold_vietnamese(&ch.to_string()));
                if acc_folded.len() == target_folded.len() {
                    if acc_folded == target_folded {
                        let end_b = b_idx + ch.len_utf8();
                        let boundary_ok = rest[end_b..]
                            .chars()
                            .next()
                            .map(|n| !n.is_alphanumeric())
                            .unwrap_or(true);
                        if boundary_ok {
                            return Some(end_b);
                        }
                    }
                    return None;
                } else if acc_folded.len() > target_folded.len()
                    || !target_folded.starts_with(&acc_folded)
                {
                    return None;
                }
            }
            None
        };

        // 1. Check `@All` / `@Tất cả` / `@Mọi người`
        let mut matched: Option<(usize, Option<String>, bool)> = None;
        for all_kw in ["moi nguoi", "tat ca", "all"] {
            if let Some(end_b) = match_prefix_len(after_at, all_kw) {
                matched = Some((end_b, None, true));
                break;
            }
        }

        // 2. Check known contacts (sorted longest first so multi-word Vietnamese names match cleanly)
        if matched.is_none() {
            for (uid, _name, folded) in known_contacts {
                if folded.len() < 2 {
                    continue;
                }
                if let Some(end_b) = match_prefix_len(after_at, folded) {
                    matched = Some((end_b, Some(uid.clone()), false));
                    break;
                }
            }
        }

        // 3. Fallback: capture `@Word` (or `@Word1 Word2` if Word2 starts with uppercase, typical VN name)
        let (end_b, target_id, is_all) = if let Some(m) = matched {
            m
        } else {
            let mut end_first = 0usize;
            for (b_idx, ch) in after_at.char_indices() {
                if ch.is_alphanumeric() || ch == '_' || ch == '-' || ch == '.' {
                    end_first = b_idx + ch.len_utf8();
                } else {
                    break;
                }
            }
            let mut final_end = end_first;
            // Optionally include a 2nd capitalized word (e.g. `@Minh Anh`)
            if after_at[end_first..].starts_with(' ') {
                let rem = &after_at[end_first + 1..];
                if rem.chars().next().is_some_and(|c| c.is_uppercase()) {
                    let mut end_second = 0usize;
                    for (b_idx, ch) in rem.char_indices() {
                        if ch.is_alphanumeric() || ch == '_' || ch == '-' {
                            end_second = b_idx + ch.len_utf8();
                        } else {
                            break;
                        }
                    }
                    if end_second > 0 {
                        final_end = end_first + 1 + end_second;
                    }
                }
            }
            (final_end, None, false)
        };

        if end_b == 0 {
            out.push(MentionPiece::Plain("@".into()));
            cursor = at_idx + 1;
        } else {
            let disp = input[at_idx..at_idx + 1 + end_b].to_string();
            out.push(MentionPiece::Mention {
                display: disp,
                target_id,
                is_all,
            });
            cursor = at_idx + 1 + end_b;
        }
    }

    if cursor < input.len() {
        if let Some(MentionPiece::Plain(ref mut prev)) = out.last_mut() {
            prev.push_str(&input[cursor..]);
        } else {
            out.push(MentionPiece::Plain(input[cursor..].to_string()));
        }
    }
    out
}

fn days_until_birthday_md(dob_md: &str, today: chrono::NaiveDate) -> i64 {
    let parts: Vec<&str> = dob_md.trim().split('/').collect();
    if parts.len() < 2 {
        return 999;
    }
    let (Ok(d), Ok(m)) = (parts[0].parse::<u32>(), parts[1].parse::<u32>()) else {
        return 999;
    };
    let year = today.year();
    let candidate = chrono::NaiveDate::from_ymd_opt(year, m, d)
        .or_else(|| if m == 2 && d == 29 { chrono::NaiveDate::from_ymd_opt(year, 2, 28) } else { None });
    let Some(mut target) = candidate else {
        return 999;
    };
    if target < today {
        let next_y = year + 1;
        target = chrono::NaiveDate::from_ymd_opt(next_y, m, d)
            .or_else(|| if m == 2 && d == 29 { chrono::NaiveDate::from_ymd_opt(next_y, 2, 28) } else { None })
            .unwrap_or(target);
    }
    (target - today).num_days().max(0)
}

fn thread_matches_query(thread: &ThreadRecord, send2me_id: &str, folded_q: &str) -> bool {
    if fold_vietnamese(&thread.name).contains(folded_q) {
        return true;
    }
    let is_cloud = (!send2me_id.is_empty() && thread.id == send2me_id)
        || fold_vietnamese(&thread.name).contains("cloud cua toi")
        || fold_vietnamese(&thread.name).contains("my document");
    if is_cloud {
        const ALIASES: &[&str] = &[
            "my documents",
            "my document",
            "cloud cua toi",
            "cloud",
            "luu tru",
            "tai lieu",
            "send2me",
        ];
        if ALIASES.iter().any(|a| a.contains(folded_q) || folded_q.contains(a)) {
            return true;
        }
    }
    false
}

fn thread_has_mention(thread: &ThreadRecord, own_name_folded: &str) -> bool {
    let prev_f = fold_vietnamese(&thread.last_preview);
    if !prev_f.contains('@') {
        return false;
    }
    if prev_f.contains("@all")
        || prev_f.contains("@tat ca")
        || prev_f.contains("@moi nguoi")
    {
        return true;
    }
    if !own_name_folded.is_empty() && prev_f.contains(&format!("@{own_name_folded}")) {
        return true;
    }
    // Also match first/last word of own name (e.g. @thuan for "bao thuan")
    if let Some(last_word) = own_name_folded.split_whitespace().last() {
        if last_word.len() >= 2 && prev_f.contains(&format!("@{last_word}")) {
            return true;
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn draw_thread_card(
    ui: &mut egui::Ui,
    thread: &ThreadRecord,
    selected: bool,
    compact: bool,
    avatar_tex: Option<&TextureHandle>,
    typing_preview: Option<&str>,
    peer_is_online: bool,
    emoji_textures: &HashMap<String, TextureHandle>,
    emoji_reqs: &mut Vec<String>,
    p: &Palette,
) -> egui::Response {
    let row_h = if compact { 48.0 } else { 66.0 };
    let desired = Vec2::new(ui.available_width(), row_h);
    let (rect, resp) = ui.allocate_exact_size(desired, Sense::click());

    let bg = if selected {
        p.sidebar_selected
    } else if resp.hovered() {
        p.sidebar_hover
    } else {
        Color32::TRANSPARENT
    };

    let card_rect = rect.shrink2(Vec2::new(6.0, if compact { 1.0 } else { 2.0 }));
    ui.painter()
        .rect_filled(card_rect, CornerRadius::same(10), bg);

    let ava_r = if compact { 16.0 } else { 20.0 };
    let ava_center = Pos2::new(card_rect.min.x + if compact { 23.0 } else { 28.0 }, card_rect.center().y);
    let ava_ring_bg = if selected {
        p.sidebar_selected
    } else {
        p.sidebar_bg
    };
    theme::draw_avatar(
        ui,
        ava_center,
        ava_r,
        &thread.id,
        &thread.name,
        thread.is_group,
        avatar_tex,
        ava_ring_bg,
    );
    if peer_is_online && !thread.is_group {
        let dot_off = if compact { 11.0 } else { 14.0 };
        let dot = Pos2::new(ava_center.x + dot_off, ava_center.y + dot_off);
        ui.painter().circle_filled(dot, 5.2, ava_ring_bg);
        ui.painter().circle_filled(dot, 3.8, p.online_green);
    }

    let painter = ui.painter();
    let text_left = card_rect.min.x + if compact { 46.0 } else { 58.0 };
    let text_right = card_rect.max.x - 10.0;

    let ts_str = format_thread_time(thread.last_ts_ms);
    let ts_width = if ts_str.is_empty() { 0.0 } else { 52.0 };
    let flags_prefix = match (thread.is_pinned, thread.is_muted) {
        (true, true) => "📌🔕 ",
        (true, false) => "📌 ",
        (false, true) => "🔕 ",
        (false, false) => "",
    };
    let max_name_chars =
        (((text_right - text_left - ts_width) / 7.4).max(10.0)) as usize;
    let display_name = truncate_chars(&format!("{flags_prefix}{}", thread.name), max_name_chars);

    let name_y = card_rect.min.y + if compact { 6.0 } else { 13.0 };
    let name_pos = Pos2::new(text_left, name_y);
    paint_text_with_twemoji(
        painter,
        name_pos,
        &display_name,
        if compact { 13.0 } else { 14.0 },
        p.text_primary,
        text_right - ts_width,
        emoji_textures,
        emoji_reqs,
    );

    if !ts_str.is_empty() {
        painter.text(
            Pos2::new(text_right, name_y + 1.0),
            Align2::RIGHT_TOP,
            ts_str,
            egui::FontId::proportional(if compact { 10.5 } else { 11.5 }),
            p.text_muted,
        );
    }

    let badge_txt = if thread.unread_count > 99 {
        "99+".into()
    } else if thread.unread_count > 0 {
        thread.unread_count.to_string()
    } else {
        String::new()
    };
    let bw = if badge_txt.is_empty() {
        0.0
    } else {
        (badge_txt.len() as f32 * 6.8 + 12.0).max(20.0)
    };
    let unread_reserve = if bw > 0.0 { bw + 12.0 } else { 0.0 };
    let max_prev_chars = (((text_right - text_left - unread_reserve) / 7.2).max(10.0)) as usize;
    let (preview_shown, preview_color) = if let Some(tp) = typing_preview {
        (truncate_chars(tp, max_prev_chars), p.accent)
    } else {
        let preview_clean = clean_preview_text(&thread.last_preview, thread.is_group);
        let col = if thread.unread_count > 0 {
            p.text_primary
        } else {
            p.text_muted
        };
        (truncate_chars(&preview_clean, max_prev_chars), col)
    };

    let prev_y = card_rect.min.y + if compact { 24.0 } else { 35.0 };
    paint_text_with_twemoji(
        painter,
        Pos2::new(text_left, prev_y),
        &preview_shown,
        if compact { 11.5 } else { 12.5 },
        preview_color,
        text_right - unread_reserve,
        emoji_textures,
        emoji_reqs,
    );

    if thread.unread_count > 0 {
        let b_rect = Rect::from_center_size(
            Pos2::new(text_right - bw * 0.5, prev_y + 7.0),
            Vec2::new(bw, 17.0),
        );
        let badge_col = if thread.is_muted {
            p.text_muted
        } else {
            p.badge_red
        };
        painter.rect_filled(b_rect, CornerRadius::same(9), badge_col);
        painter.text(
            b_rect.center(),
            Align2::CENTER_CENTER,
            badge_txt,
            egui::FontId::proportional(10.5),
            Color32::WHITE,
        );
    }

    resp
}

fn draw_date_divider(ui: &mut egui::Ui, label: &str, p: &Palette) {
    ui.add_space(10.0);
    ui.vertical_centered(|ui| {
        Frame::new()
            .fill(p.date_pill_bg)
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::symmetric(12, 3))
            .show(ui, |ui| {
                ui.label(RichText::new(label).size(11.5).color(p.date_pill_text));
            });
    });
    ui.add_space(6.0);
}

#[allow(clippy::too_many_arguments)]
fn dashboard_kpi_card(
    ui: &mut egui::Ui,
    p: &Palette,
    title: &str,
    big_value: &str,
    sub1: &str,
    sub2: &str,
    accent: Color32,
    progress: Option<f32>,
) -> egui::Response {
    let frame_resp = Frame::new()
        .fill(p.surface_bg)
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(CornerRadius::same(14))
        .inner_margin(Margin::same(14))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.set_min_height(106.0);
            ui.label(RichText::new(title).small().strong().color(p.text_muted));
            ui.add_space(6.0);
            ui.label(RichText::new(big_value).size(22.0).strong().color(accent));
            ui.add_space(4.0);
            ui.add(
                egui::Label::new(RichText::new(sub1).small().color(p.text_primary)).truncate(),
            );
            ui.add(
                egui::Label::new(RichText::new(sub2).small().color(p.text_muted)).truncate(),
            );
            if let Some(frac) = progress {
                ui.add_space(6.0);
                let (r, _) = ui.allocate_exact_size(
                    Vec2::new(ui.available_width(), 6.0),
                    Sense::hover(),
                );
                ui.painter()
                    .rect_filled(r, CornerRadius::same(3), p.input_bg);
                let fill_w =
                    (r.width() * frac.clamp(0.0, 1.0)).max(if frac > 0.0 { 4.0 } else { 0.0 });
                if fill_w > 0.0 {
                    ui.painter().rect_filled(
                        Rect::from_min_size(r.min, Vec2::new(fill_w, r.height())),
                        CornerRadius::same(3),
                        accent,
                    );
                }
            }
        });
    let click_resp = ui.interact(
        frame_resp.response.rect,
        ui.id().with(("kpi_card", title)),
        Sense::click(),
    );
    if click_resp.hovered() {
        ui.painter().rect_stroke(
            frame_resp.response.rect,
            CornerRadius::same(14),
            Stroke::new(1.2_f32, accent.gamma_multiply(0.65)),
            egui::StrokeKind::Inside,
        );
    }
    click_resp
}

fn format_vi_int(n: i64) -> String {
    let neg = n < 0;
    let s = n.unsigned_abs().to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 3 + 1);
    if neg {
        out.push('-');
    }
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i).is_multiple_of(3) {
            out.push('.');
        }
        out.push(b as char);
    }
    out
}

fn settings_card(
    ui: &mut egui::Ui,
    p: &Palette,
    title: &str,
    add_body: impl FnOnce(&mut egui::Ui),
) {
    Frame::new()
        .fill(p.surface_bg)
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new(title)
                    .size(15.0)
                    .strong()
                    .color(p.text_primary),
            );
            ui.add_space(6.0);
            add_body(ui);
        });
}

fn s3_fields(ui: &mut egui::Ui, cfg: &mut crate::config::S3EndpointConfig) {
    ui.horizontal(|ui| {
        ui.label("Endpoint:");
        ui.add(TextEdit::singleline(&mut cfg.endpoint).desired_width(380.0));
    });
    ui.horizontal(|ui| {
        ui.label("Bucket:");
        ui.add(TextEdit::singleline(&mut cfg.bucket).desired_width(180.0));
        ui.label("Region:");
        ui.add(TextEdit::singleline(&mut cfg.region).desired_width(120.0));
    });
    ui.horizontal(|ui| {
        ui.label("Access Key:");
        ui.add(TextEdit::singleline(&mut cfg.access_key_id).desired_width(240.0));
    });
    ui.horizontal(|ui| {
        ui.label("Secret Key:");
        ui.add(
            TextEdit::singleline(&mut cfg.secret_access_key)
                .password(true)
                .desired_width(240.0),
        );
    });
}

fn clean_preview_text(raw: &str, is_group: bool) -> String {
    let one_line: String = raw
        .chars()
        .map(|c| if c == '\n' || c == '\r' || c == '\t' { ' ' } else { c })
        .collect();
    let trimmed = one_line.trim();
    if trimmed.is_empty() {
        return if is_group {
            "Nhóm trò chuyện".into()
        } else {
            "Chưa có tin nhắn".into()
        };
    }
    match trimmed {
        "[Hình ảnh]" => "📷 Hình ảnh".into(),
        "[Tệp đính kèm]" => "📎 Tệp đính kèm".into(),
        "[Sticker]" => "Sticker".into(),
        "[Tin nhắn thoại]" => "🎤 Tin nhắn thoại".into(),
        "[Video]" => "🎬 Video".into(),
        other => other.to_string(),
    }
}

fn format_thread_time(ts_ms: i64) -> String {
    if ts_ms <= 0 {
        return String::new();
    }
    let Some(dt) = Local.timestamp_millis_opt(ts_ms).single() else {
        return String::new();
    };
    let now = Local::now();
    if dt.date_naive() == now.date_naive() {
        dt.format("%H:%M").to_string()
    } else if (now.date_naive() - dt.date_naive()).num_days() == 1 {
        "Hôm qua".into()
    } else if dt.year() == now.year() {
        dt.format("%d/%m").to_string()
    } else {
        dt.format("%d/%m/%y").to_string()
    }
}

fn format_date_divider(ts_ms: i64) -> String {
    let Some(dt) = Local.timestamp_millis_opt(ts_ms).single() else {
        return String::new();
    };
    let now = Local::now();
    let diff = (now.date_naive() - dt.date_naive()).num_days();
    if diff == 0 {
        "Hôm nay".into()
    } else if diff == 1 {
        "Hôm qua".into()
    } else {
        dt.format("%d/%m/%Y").to_string()
    }
}

fn mask_circle_rgba(width: u32, height: u32, rgba: &mut [u8]) {
    let cx = width as f32 * 0.5;
    let cy = height as f32 * 0.5;
    let radius = cx.min(cy);
    for y in 0..height {
        for x in 0..width {
            let dx = x as f32 + 0.5 - cx;
            let dy = y as f32 + 0.5 - cy;
            let dist = (dx * dx + dy * dy).sqrt();
            let alpha_idx = ((y * width + x) * 4 + 3) as usize;
            if alpha_idx < rgba.len() {
                if dist >= radius {
                    rgba[alpha_idx] = 0;
                } else if dist > radius - 1.2 {
                    let frac = (radius - dist) / 1.2;
                    rgba[alpha_idx] = ((rgba[alpha_idx] as f32) * frac).round() as u8;
                }
            }
        }
    }
}

fn fit_size(orig: Vec2, max_box: Vec2) -> Vec2 {
    if orig.x <= 0.0 || orig.y <= 0.0 {
        return Vec2::new(64.0, 64.0);
    }
    let scale = (max_box.x / orig.x).min(max_box.y / orig.y).min(1.0);
    Vec2::new((orig.x * scale).max(24.0), (orig.y * scale).max(24.0))
}

fn format_bytes(bytes: i64) -> String {
    let b = bytes.max(0) as f64;
    if b >= 1024.0 * 1024.0 {
        format!("{:.2} MB", b / (1024.0 * 1024.0))
    } else if b >= 1024.0 {
        format!("{:.1} KB", b / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (idx, ch) in s.chars().enumerate() {
        if idx >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

fn draw_qr_matrix(ui: &mut egui::Ui, width: usize, modules: &[bool], size_px: f32) {
    let quiet = 2usize;
    let total = width + quiet * 2;
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size_px), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(8), Color32::WHITE);
    let cell = size_px / total as f32;
    for y in 0..width {
        for x in 0..width {
            if modules[y * width + x] {
                let min = Pos2::new(
                    rect.min.x + (x + quiet) as f32 * cell,
                    rect.min.y + (y + quiet) as f32 * cell,
                );
                let max = Pos2::new(min.x + cell + 0.5, min.y + cell + 0.5);
                painter.rect_filled(
                    Rect::from_min_max(min, max),
                    CornerRadius::ZERO,
                    Color32::BLACK,
                );
            }
        }
    }
}

/// Detect Ctrl+V rising edge on Windows so clipboard images work even when egui-winit
/// intercepts the key event for text-only paste handling.
#[cfg(windows)]
fn poll_win32_ctrl_v_edge(window_focused: bool, prev_down: &mut bool) -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL};

    // SAFETY: GetAsyncKeyState is a pure Win32 keyboard query taking virtual-key constants.
    let v_state = unsafe { GetAsyncKeyState(0x56 /* 'V' */) as u16 };
    let ctrl_state = unsafe { GetAsyncKeyState(VK_CONTROL as i32) as u16 };
    if !window_focused {
        // Drain the latched press bit while unfocused so Alt+Tab never triggers a stale paste.
        *prev_down = false;
        return false;
    }
    let ctrl_down = (ctrl_state & 0x8000) != 0;
    let v_down = (v_state & 0x8000) != 0;
    let v_pressed_since_last = (v_state & 0x0001) != 0;
    let now_down = ctrl_down && v_down;
    let triggered = (now_down && !*prev_down) || (ctrl_down && v_pressed_since_last && !*prev_down);
    *prev_down = now_down;
    triggered
}

#[cfg(not(windows))]
fn poll_win32_ctrl_v_edge(_window_focused: bool, _prev_down: &mut bool) -> bool {
    false
}

/// Read copied file paths (`CF_HDROP`) from the Windows clipboard (e.g., Ctrl+C on an image in Explorer).
#[cfg(windows)]
fn read_clipboard_file_paths() -> Vec<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, OpenClipboard,
    };
    use windows_sys::Win32::UI::Shell::{DragQueryFileW, HDROP};

    const CF_HDROP: u32 = 15;
    let mut paths = Vec::new();
    // SAFETY: Standard Win32 OpenClipboard -> GetClipboardData(CF_HDROP) -> DragQueryFileW -> CloseClipboard.
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return paths;
        }
        let handle = GetClipboardData(CF_HDROP);
        if !handle.is_null() {
            let hdrop = handle as HDROP;
            let count = DragQueryFileW(hdrop, u32::MAX, std::ptr::null_mut(), 0);
            for idx in 0..count.min(32) {
                let len = DragQueryFileW(hdrop, idx, std::ptr::null_mut(), 0);
                if len == 0 {
                    continue;
                }
                let mut buf = vec![0u16; (len + 1) as usize];
                let copied = DragQueryFileW(hdrop, idx, buf.as_mut_ptr(), len + 1);
                if copied > 0 {
                    let os = OsString::from_wide(&buf[..copied as usize]);
                    let pb = PathBuf::from(os);
                    if pb.is_file() {
                        paths.push(pb);
                    }
                }
            }
        }
        CloseClipboard();
    }
    paths
}

#[cfg(not(windows))]
fn read_clipboard_file_paths() -> Vec<PathBuf> {
    Vec::new()
}

/// Convert a character index to a UTF-8 byte offset safely.
fn char_idx_to_byte(text: &str, char_idx: usize) -> usize {
    text.char_indices()
        .nth(char_idx)
        .map(|(b, _)| b)
        .unwrap_or(text.len())
}

/// Replace `[start_char..end_char]` in `text` with `replacement`, returning `(new_text, new_cursor_char_idx)`.
fn replace_char_range(
    text: &str,
    start_char: usize,
    end_char: usize,
    replacement: &str,
) -> (String, usize) {
    let start_b = char_idx_to_byte(text, start_char);
    let end_b = char_idx_to_byte(text, end_char).max(start_b);
    let mut out = String::with_capacity(text.len() - (end_b - start_b) + replacement.len());
    out.push_str(&text[..start_b]);
    out.push_str(replacement);
    out.push_str(&text[end_b..]);
    let new_cursor = start_char + replacement.chars().count();
    (out, new_cursor)
}

/// Detect an active `/shortcut` trigger when `/` is typed at the start of the input or current line
/// with no whitespace between `/` and `cursor_char_idx`.
fn detect_slash_trigger(text: &str, cursor_char_idx: usize) -> Option<(usize, String)> {
    let cursor_b = char_idx_to_byte(text, cursor_char_idx);
    let before = &text[..cursor_b];
    let line_start_b = before.rfind('\n').map(|i| i + 1).unwrap_or(0);
    let line_prefix = &before[line_start_b..];
    let rest = line_prefix.strip_prefix('/')?;
    if rest.chars().count() > 24 || rest.chars().any(char::is_whitespace) {
        return None;
    }
    let slash_char_idx = text[..line_start_b].chars().count();
    Some((slash_char_idx, rest.to_string()))
}

/// Detect an active `@query` trigger immediately preceding `cursor_char_idx` (ignoring emails and
/// already-committed `@DisplayName` spans in `committed`).
fn detect_mention_trigger(
    text: &str,
    cursor_char_idx: usize,
    committed: &[ComposerMention],
) -> Option<(usize, String)> {
    let cursor_b = char_idx_to_byte(text, cursor_char_idx);
    let before = &text[..cursor_b];
    let line_start_b = before.rfind('\n').map(|i| i + 1).unwrap_or(0);
    let line_before = &before[line_start_b..];
    let rel_at_b = line_before.rfind('@')?;
    let at_b = line_start_b + rel_at_b;
    // Must be at start of string/line or preceded by whitespace (avoids matching `a@b.com`)
    if at_b > 0 {
        let prev_ch = text[..at_b].chars().next_back()?;
        if !prev_ch.is_whitespace() {
            return None;
        }
    }
    let query = &text[at_b + 1..cursor_b];
    if query.chars().count() > 30 || query.contains('\n') || query.contains('@') {
        return None;
    }
    // If this `@` already belongs to a committed mention followed by whitespace, don't reopen popup
    let from_at = &text[at_b..cursor_b];
    for m in committed {
        if let Some(after) = from_at.strip_prefix(&m.display) {
            if after.starts_with(char::is_whitespace) {
                return None;
            }
        }
    }
    let at_char_idx = text[..at_b].chars().count();
    Some((at_char_idx, query.to_string()))
}

/// Compute exact UTF-16 `MentionSpec` entries (`pos`, `len`, `uid`, `type`) from the final outgoing
/// group message text and the user's selected mentions (also auto-detecting manual `@All`).
fn build_outgoing_mentions(
    text: &str,
    selected: &[ComposerMention],
    is_group: bool,
) -> Vec<MentionSpec> {
    if !is_group || text.is_empty() {
        return Vec::new();
    }
    let mut specs: Vec<MentionSpec> = Vec::new();
    let mut used_ranges: Vec<(usize, usize)> = Vec::new();

    for m in selected {
        if m.display.is_empty() || m.uid.is_empty() {
            continue;
        }
        let mut search_from = 0usize;
        while let Some(rel) = text[search_from..].find(&m.display) {
            let start_b = search_from + rel;
            let end_b = start_b + m.display.len();
            let overlaps = used_ranges
                .iter()
                .any(|&(s, e)| start_b < e && end_b > s);
            if !overlaps {
                let pos = text[..start_b].encode_utf16().count();
                let len = m.display.encode_utf16().count();
                specs.push(MentionSpec::user(m.uid.clone(), pos, len));
                used_ranges.push((start_b, end_b));
                break;
            }
            search_from = end_b;
        }
    }

    // Also auto-detect any manually typed `@All` (case-insensitive word boundary)
    let lower = text.to_ascii_lowercase();
    let mut scan = 0usize;
    while let Some(rel) = lower[scan..].find("@all") {
        let start_b = scan + rel;
        let end_b = start_b + 4;
        let prev_ok = start_b == 0
            || text[..start_b]
                .chars()
                .next_back()
                .is_some_and(char::is_whitespace);
        let next_ok = end_b == text.len()
            || text[end_b..]
                .chars()
                .next()
                .is_some_and(|c| !c.is_alphanumeric());
        let overlaps = used_ranges
            .iter()
            .any(|&(s, e)| start_b < e && end_b > s);
        if prev_ok && next_ok && !overlaps {
            let pos = text[..start_b].encode_utf16().count();
            specs.push(MentionSpec::all(pos, 4));
            used_ranges.push((start_b, end_b));
        }
        scan = end_b;
    }

    specs.sort_by_key(|m| m.pos);
    specs
}

#[derive(Debug, Clone, Copy)]
struct BubbleLayoutPlan {
    inner_w: f32,
    inline_ts: bool,
}

#[derive(Debug, Clone, Copy)]
struct DisplayGroupMeta<'a> {
    sender_id: &'a str,
    is_self: bool,
    first_ts_ms: i64,
    last_ts_ms: i64,
    day_key: Option<(i32, u32, u32)>,
}

fn display_group_meta<'a>(
    group: &ChatDisplayGroup,
    msgs: &'a [MessageRecord],
) -> DisplayGroupMeta<'a> {
    let (first, last) = match group {
        ChatDisplayGroup::Album(indices) => (
            &msgs[indices[0]],
            &msgs[*indices.last().unwrap_or(&indices[0])],
        ),
        ChatDisplayGroup::Single(idx) => (&msgs[*idx], &msgs[*idx]),
    };
    let day_key = Local
        .timestamp_millis_opt(first.ts_ms)
        .single()
        .map(|dt| (dt.year(), dt.month(), dt.day()));
    DisplayGroupMeta {
        sender_id: first.sender_id.as_str(),
        is_self: first.is_self,
        first_ts_ms: first.ts_ms,
        last_ts_ms: last.ts_ms,
        day_key,
    }
}

/// Two consecutive messages belong to the same visual bubble cluster when they share the same
/// sender, calendar day, and are sent within 5 minutes of each other.
fn are_same_bubble_cluster(prev: &DisplayGroupMeta<'_>, cur: &DisplayGroupMeta<'_>) -> bool {
    const CLUSTER_WINDOW_MS: i64 = 300_000;
    prev.is_self == cur.is_self
        && prev.sender_id == cur.sender_id
        && prev.day_key == cur.day_key
        && (cur.first_ts_ms - prev.last_ts_ms).abs() <= CLUSTER_WINDOW_MS
}

/// Smart Telegram / iMessage / modern Zalo PC per-corner bubble rounding:
/// large smooth outer corners (`17px`), tight joined seams (`5px`) inside a cluster,
/// and a subtle directional corner (`5px`) at the bottom-outer tail of each cluster.
fn bubble_corner_radius(is_self: bool, same_prev: bool, same_next: bool) -> CornerRadius {
    const R_OUTER: u8 = 17;
    const R_JOIN: u8 = 5;
    const R_TAIL: u8 = 5;
    if is_self {
        CornerRadius {
            nw: R_OUTER,
            sw: R_OUTER,
            ne: if same_prev { R_JOIN } else { R_OUTER },
            se: if same_next { R_JOIN } else { R_TAIL },
        }
    } else {
        CornerRadius {
            ne: R_OUTER,
            se: R_OUTER,
            nw: if same_prev { R_JOIN } else { R_OUTER },
            sw: if same_next { R_JOIN } else { R_TAIL },
        }
    }
}

fn lift_bubble_fill(base: Color32, dark: bool) -> Color32 {
    if dark {
        Color32::from_rgb(
            base.r().saturating_add(8),
            base.g().saturating_add(8),
            base.b().saturating_add(8),
        )
    } else {
        Color32::from_rgb(
            base.r().saturating_sub(6),
            base.g().saturating_sub(6),
            base.b().saturating_sub(6),
        )
    }
}

/// Build a sleek modern message bubble `Frame` with subtle hairline micro-stroke & soft static shadow.
fn modern_bubble_frame(
    p: &Palette,
    is_self: bool,
    is_hovered: bool,
    is_search_hit: bool,
    corners: CornerRadius,
    margin: Margin,
) -> Frame {
    let base_fill = if is_self {
        p.bubble_self_bg
    } else {
        p.bubble_other_bg
    };
    let fill = if is_hovered {
        lift_bubble_fill(base_fill, p.dark)
    } else {
        base_fill
    };
    let stroke = if is_search_hit {
        Stroke::new(2.0_f32, p.warn_amber)
    } else {
        let b = if is_self {
            p.bubble_self_border
        } else {
            p.bubble_other_border
        };
        let alpha = if p.dark { 62 } else { 95 };
        Stroke::new(
            0.75_f32,
            Color32::from_rgba_unmultiplied(b.r(), b.g(), b.b(), alpha),
        )
    };
    let shadow = Shadow {
        offset: [0, 1],
        blur: if p.dark { 4 } else { 5 },
        spread: 0,
        color: Color32::from_black_alpha(if p.dark { 48 } else { 16 }),
    };
    Frame::new()
        .fill(fill)
        .stroke(stroke)
        .shadow(shadow)
        .corner_radius(corners)
        .inner_margin(margin)
}

fn is_pure_plain_text(text: &str) -> bool {
    if text.trim().is_empty() || text.contains('@') || !extract_urls(text).is_empty() {
        return false;
    }
    !emoji::split_text_and_emojis(text)
        .iter()
        .any(|s| matches!(s, TextSegment::Emoji { .. }))
}

/// Measure exact laid-out width of plain text using `egui`'s own `Fonts::layout`, and decide
/// whether the compact timestamp fits inline on the last visual line without wrapping or overlap.
fn measure_plain_bubble_width(
    ui: &egui::Ui,
    text: &str,
    ts_text: &str,
    max_bubble_w: f32,
) -> BubbleLayoutPlan {
    let body_font = egui::TextStyle::Body.resolve(ui.style());
    let ts_font = egui::FontId::proportional(10.5);
    let ts_w = ui.fonts(|f| {
        f.layout_no_wrap(ts_text.to_string(), ts_font, Color32::WHITE)
            .size()
            .x
    });
    if text.trim().is_empty() {
        return BubbleLayoutPlan {
            inner_w: (ts_w + 12.0).clamp(48.0, max_bubble_w),
            inline_ts: false,
        };
    }

    let galley = ui.fonts(|f| {
        f.layout(
            text.to_string(),
            body_font,
            Color32::WHITE,
            max_bubble_w,
        )
    });
    let mut max_line_w = 0.0_f32;
    let mut last_line_w = 0.0_f32;
    for row in &galley.rows {
        let rw = row.rect.width();
        max_line_w = max_line_w.max(rw);
        last_line_w = rw;
    }

    const TS_GAP: f32 = 12.0;
    let inline_ts = !galley.rows.is_empty() && (last_line_w + TS_GAP + ts_w + 3.0 <= max_bubble_w);
    let inner_w = if inline_ts {
        max_line_w
            .max(last_line_w + TS_GAP + ts_w)
            .add_cushion(3.0)
            .clamp(48.0, max_bubble_w)
    } else {
        max_line_w
            .max(ts_w)
            .add_cushion(3.0)
            .clamp(48.0, max_bubble_w)
    };
    BubbleLayoutPlan { inner_w, inline_ts }
}

trait FloatCushion {
    fn add_cushion(self, extra: f32) -> f32;
}

impl FloatCushion for f32 {
    fn add_cushion(self, extra: f32) -> f32 {
        (self + extra).ceil()
    }
}

fn measure_rich_or_plain_width(ui: &egui::Ui, text: &str, max_bubble_w: f32) -> f32 {
    let body_font = egui::TextStyle::Body.resolve(ui.style());
    let mut max_w = 0.0_f32;
    for line in text.lines() {
        let segs = emoji::split_text_and_emojis(line);
        let mut line_w = 0.0_f32;
        let has_at = line.contains('@');
        for seg in segs {
            match seg {
                TextSegment::Emoji { .. } => {
                    line_w += 21.0;
                }
                TextSegment::Text(chunk) => {
                    let w = ui.fonts(|f| {
                        f.layout_no_wrap(chunk.to_string(), body_font.clone(), Color32::WHITE)
                            .size()
                            .x
                    });
                    line_w += if has_at { w * 1.07 + 4.0 } else { w + 3.0 };
                }
            }
        }
        max_w = max_w.max(line_w.min(max_bubble_w));
    }
    (max_w + 6.0).ceil().clamp(48.0, max_bubble_w)
}

#[cfg(test)]
mod mention_tests {
    use super::*;

    #[test]
    fn smart_bubble_corner_radius_groups_and_tails_properly() {
        // Standalone outgoing bubble: smooth 17px outer corners, subtle 5px bottom-right tail
        let single_me = bubble_corner_radius(true, false, false);
        assert_eq!((single_me.nw, single_me.ne, single_me.sw, single_me.se), (17, 17, 17, 5));

        // Middle outgoing bubble in a burst: flat joined right edge (ne=5, se=5)
        let mid_me = bubble_corner_radius(true, true, true);
        assert_eq!((mid_me.nw, mid_me.ne, mid_me.sw, mid_me.se), (17, 5, 17, 5));

        // First incoming bubble in a burst: top-left 17px, bottom-left 5px seam
        let first_other = bubble_corner_radius(false, false, true);
        assert_eq!(
            (first_other.nw, first_other.ne, first_other.sw, first_other.se),
            (17, 17, 5, 17)
        );
    }

    #[test]
    fn bubble_cluster_splits_after_five_minute_gap() {
        let a = DisplayGroupMeta {
            sender_id: "u1",
            is_self: true,
            first_ts_ms: 1_000_000,
            last_ts_ms: 1_000_000,
            day_key: Some((2026, 12, 25)),
        };
        let b_close = DisplayGroupMeta {
            first_ts_ms: 1_120_000,
            last_ts_ms: 1_120_000,
            ..a
        };
        let c_far = DisplayGroupMeta {
            first_ts_ms: 1_400_000,
            last_ts_ms: 1_400_000,
            ..a
        };
        assert!(are_same_bubble_cluster(&a, &b_close));
        assert!(!are_same_bubble_cluster(&a, &c_far));
    }

    #[test]
    fn splits_mentions_with_multword_vietnamese_names_and_ignores_emails() {
        let contacts = vec![
            ("u1".into(), "Bảo Thuận".into(), fold_vietnamese("Bảo Thuận")),
            ("u2".into(), "Lan".into(), fold_vietnamese("Lan")),
        ];
        let pieces = split_text_and_mentions(
            "Chào @Bảo Thuận và @All gửi về test@gmail.com nhé @Lan!",
            &contacts,
        );
        assert!(pieces.iter().any(|p| matches!(
            p,
            MentionPiece::Mention { display, target_id: Some(id), is_all: false }
            if display == "@Bảo Thuận" && id == "u1"
        )));
        assert!(pieces.iter().any(|p| matches!(
            p,
            MentionPiece::Mention { display, target_id: None, is_all: true }
            if display == "@All"
        )));
        assert!(pieces.iter().any(|p| matches!(
            p,
            MentionPiece::Mention { display, target_id: Some(id), is_all: false }
            if display == "@Lan" && id == "u2"
        )));
        // Email address must stay Plain, never parsed as a Mention
        assert!(pieces.iter().any(|p| matches!(
            p,
            MentionPiece::Plain(s) if s.contains("test@gmail.com")
        )));
    }

    #[test]
    fn detects_mention_and_slash_triggers_accurately() {
        assert_eq!(detect_slash_trigger("/st", 3), Some((0, "st".into())));
        assert_eq!(detect_slash_trigger("Dòng 1\n/dc", 10), Some((7, "dc".into())));
        assert_eq!(detect_slash_trigger("https://zalo.me", 15), None);
        assert_eq!(detect_slash_trigger("/stk xong", 9), None);

        let committed = vec![ComposerMention {
            uid: "u1".into(),
            display: "@Bảo Thuận".into(),
        }];
        assert_eq!(
            detect_mention_trigger("Chào @th", 8, &[]),
            Some((5, "th".into()))
        );
        assert_eq!(detect_mention_trigger("mail@gmail.com", 14, &[]), None);
        // Once `@Bảo Thuận ` is committed, typing more words must NOT reopen popup
        assert_eq!(
            detect_mention_trigger("@Bảo Thuận ơi kiểm tra", 22, &committed),
            None
        );
        // Typing a second `@` later reopens popup at the new `@`
        assert_eq!(
            detect_mention_trigger("@Bảo Thuận và @Lan", 18, &committed),
            Some((14, "Lan".into()))
        );
    }

    #[test]
    fn builds_utf16_mention_specs_with_emoji_and_manual_all() {
        let text = "😀 @Bảo Thuận và @All kiểm hàng";
        let selected = vec![ComposerMention {
            uid: "888".into(),
            display: "@Bảo Thuận".into(),
        }];
        let specs = build_outgoing_mentions(text, &selected, true);
        assert_eq!(specs.len(), 2);
        // "😀 " is 2 UTF-16 code units + 1 space = 3
        assert_eq!(specs[0], MentionSpec::user("888", 3, 10));
        // "😀 @Bảo Thuận và " = 3 + 10 + 4 = 17
        assert_eq!(specs[1], MentionSpec::all(17, 4));
        // 1-1 chat must never emit group mention specs
        assert!(build_outgoing_mentions(text, &selected, false).is_empty());
    }

    #[test]
    fn replaces_char_range_with_vietnamese_utf8() {
        let (out, cur) = replace_char_range("Chào @th nhé", 5, 8, "@Bảo Thuận ");
        assert_eq!(out, "Chào @Bảo Thuận  nhé");
        assert_eq!(cur, 16);
    }
}
