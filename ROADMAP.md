# ZaloRust — Tài liệu Bàn giao & Lộ trình (Handoff cho chat mới)

> **Cập nhật:** 2026-12-24  
> **Workspace:** `D:\APP\zalorust`  
> **Dữ liệu test live hiện có:** `D:\APP\zalorust\test_data` (`session.dat` mã hóa DPAPI, `messages.db`, `media_cache`, `emoji_cache`, `config.toml` — **KHÔNG xóa `messages.db`**)  
> **Toolchain:** `rustc 1.100.1` / `cargo 1.100.1` tại `%USERPROFILE%\.cargo\bin` (luôn prepend `$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"` trong PowerShell)

---

## 1. Trạng thái hiện tại — **Hoàn thành Phase 1 → Phase 4 / 5 (Sẵn sàng cho Phase 5 iOS SwiftUI)**

- **Chất lượng build mới nhất (6 crates):**
  - `cargo clippy --workspace --all-targets -- -D warnings`: **0 warnings**
  - `cargo test --workspace`: **55/55 unit tests PASS** (`zalo-proto`: 32, `zalo-sync`: 11, `zalo-desktop`: 7, `zalo-store`: 4, `zalo-daemon`: 1)
  - `cargo check -p zalo-ffi`: **PASS sạch** (`zalo-proto`, `zalo-store`, `zalo-sync` giữ nguyên **0 phụ thuộc** vào `egui`, `eframe`, `tray-icon`, `windows-sys`).
  - **Đo dung lượng Release (`opt-level = 3, lto = "thin", codegen-units = 1`):**
    - `dist/ZaloRust-Setup-0.1.0-x86_64.exe` (Windows Installer chuẩn Inno Setup 6, không cần Admin, có Uninstall giữ/xóa dữ liệu): **9.99 MB**
    - `dist/ZaloRust-Portable-0.1.0-x86_64.zip`: **11.02 MB** (+ `dist/SHA256SUMS.txt`)

### Tổng kết các năng lực đã triển khai xong ở Phase 1 + Phase 2

1. **`crates/zalo-proto` (Lõi giao thức Zalo Web/PC — 27 tests pass):**
   - Mã hóa & bảo mật: AES-128/256-CBC, MD5 `signkey`, `ParamCipher v2`, `TrafficPacer` có jitter + `wait_batch()` chống ban.
   - Xác thực & quản lý phiên:
     - Đăng nhập QR thu đủ `Set-Cookie` (`zpw_sek`, `zpsid`), mọi request REST / multipart / WebSocket gửi chuẩn `Cookie: zpw_sek={sek}; _zlang=vi` + header `zpw_sek` + `Origin`/`Referer` trên danh sách host tin cậy (`*.chat.zalo.me`, `*.zdn.vn`, `*.zadn.vn`, `*.zaloapp.com`, `dlmd.me`, `zalo-api.com`).
     - `Session::check_session_status()` gọi nhẹ `/api/social/profile/me-v2` phân biệt rõ `Valid` / `Expired` (`600`, `-102`) / `Unreachable` (lỗi mạng không xóa phiên oan).
   - WebSocket nhị phân (`socket.rs`): AES-GCM, gzip/zlib, lưu con trỏ `lastActionId`, hỗ trợ `WsClientCmd::PullOlder { is_group }` (`cmd=510/511`), bắt `cmd=601 file_done`, **bắt sự kiện bị đá ra / đăng nhập nơi khác (`close code 3000`, `3003`, `1008`, `cmd=3000`, HTTP `401/403`, `error_code 600/-102`)** và tự probe `check_session_status()` sau khi rớt kết nối → dừng reconnect spam, phát `LinkStatus::AuthRejected`.
   - Danh bạ, nhóm, tin nhắn & hành động đầy đủ (`chat.rs`, `group.rs`, `history.rs`):
     - `get_friends` (`tt-profile-wpa.chat.zalo.me`), `get_all_groups` (`getlg/v4`) + `get_group_info` chia lô 15 ID (`getmg-v2`) + `sync_changed_groups`.
     - Gửi tin 1-1 / nhóm (lưu `msgId` thật từ server qua `extract_sent_msg_id`), trả lời trích dẫn (`send_reply_message`), thả 6 biểu cảm Zalo (`send_reaction`), **thu hồi mọi người** (`/api/message/undo` & `/api/group/undomsg` kèm `visibility: 0`), **xóa chỉ phía tôi** (`/api/message/delete` & `/api/group/deletemsg` kèm `onlyMe: 1`), **ghim tin nhắn** (`GROUP_BOARD` & `FRIEND_BOARD`).
     - **Bình chọn nhóm (Group Polls):** `get_poll_detail`, `vote_poll`, `create_poll`.
     - **Sticker Zalo:** Bộ 24 sticker **Củ Hành** dùng ngay (`builtin_onion_stickers`), tìm kiếm sticker (`search_stickers`), ảnh tải trực tiếp từ CDN `api.zaloapp.com/api/emoticon/sticker/webpc`, gửi sticker (`send_sticker`).
     - Phân giải phong phú mọi loại tin nhắn: `chat.photo`, `chat.gif`, `chat.doodle`, `chat.video.msg`, `chat.voice`, `chat.sticker`, `share.file`, `group.poll`, `chat.recommended`, `chat.location`, `quote`.
   - Upload ảnh & tệp (`media.rs`):
     - `upload_and_send_photo` (`photo_original/upload` → `photo_original/send`) & `upload_and_send_file` (`asyncfile/upload` + đồng bộ WS `cmd=601` → `asyncfile/msg`).
     - Chunk `1 MiB`, `post_multipart_chunk` chuẩn RFC 7578 + clean `zpw_sek` cookie, `type=11` cho nhóm / `type=2` cho 1-1, MIME đúng theo đuôi ảnh, kèm `visibility: 0` & cờ HD cho nhóm.

2. **`crates/zalo-store` (SQLite WAL + FTS5 + LRU Cache — 4 tests pass):**
   - SQLite WAL + FTS5 tìm kiếm tiếng Việt không dấu, `unread_count`, Ghim/Tắt thông báo hội thoại, `list_thread_media`, Anti-Recall (`mark_message_recalled`), `add_reaction_local`, `sync_kv`, `pending_media_downloads`.
   - `LruMediaCache` có trần dung lượng đĩa + phân vùng `thumbs/` tách riêng, sinh thumbnail WebP chất lượng tối ưu qua feature `lossy-webp` (có fallback thuần Rust cho iOS).

3. **`crates/zalo-sync` (Kho lưu trữ E2EE 2 tầng — 3 tests pass):**
   - Mã hóa đầu cuối **Argon2id + XChaCha20-Poly1305** (passphrase giữ trong RAM khi mở khóa Vault, không ghi đĩa).
   - `BlobStore` 2 tầng: Local/NAS + S3 SigV4 thuần Rust (Cloudflare R2 / Backblaze B2 / VPS MinIO), `drain_pending_media_archive`, `importer.rs` quét lọc trùng ảnh Zalo PC cũ.

4. **`crates/zalo-desktop` (Ứng dụng Windows PC `egui` — 5 tests pass):**
   - Giao diện 3 cột chuẩn Zalo PC (chế độ **Sáng/Tối**, cỡ chữ **Nhỏ/Vừa/Lớn**, lưu `config.toml`), bảo mật `session.dat` & S3 secrets bằng **Windows DPAPI** (`secure_store.rs`).
   - **Emoji màu Twemoji 72×72 PNG** cache cục bộ (`emoji.rs`) + Popover nổi gọn `368×360px` gồm 4 nhóm Emoji & tab Sticker Zalo (Củ Hành + tìm kiếm).
   - **Bong bóng chat chuẩn:** Avatar bo tròn, Quote trích dẫn xếp dọc gọn (tên trên, nội dung dưới, không tràn/ép chữ), ảnh bấm mở Lightbox (Zoom, `←`/`→`, `Esc`, Sao chép ảnh, Mở ngoài, Lưu), poster video có nút Play + giới hạn tải chủ động 250MB, thẻ Bình chọn nhóm tương tác & modal Tạo bình chọn.
   - **Menu thao tác tin nhắn đầy đủ** (chuột phải bất kỳ bong bóng nào hoặc bấm `⋯`): 6 cảm xúc màu, Trả lời, Chuyển tiếp, Sao chép chữ/ảnh/link, Mở link, Ghim tin (+ thanh tin ghim đầu chat), Xem/Mở/Lưu media, Sửa tin (thu hồi + gửi mới), Thu hồi với mọi người, Xóa chỉ ở phía tôi.
   - **Dán ảnh `Ctrl+V` trên Windows:** Bắt rising-edge `Ctrl+V` qua Win32 `GetAsyncKeyState` (vượt qua hạn chế nuốt `Ctrl+V` của `egui-winit 0.31`), hỗ trợ cả ảnh chụp màn hình/Copy Image (`arboard`) lẫn file copy từ Windows Explorer (`CF_HDROP`), nhấn `Enter` gửi luôn ảnh preview + nút `📋 Dán ảnh`.
   - **Phát hiện phiên bị đá ra / hết hạn:** Tự probe lúc khởi động + bắt WS close `3000/3003` + bắt mọi REST error `600/-102` → hiện **thanh cảnh báo đỏ nổi bật** + nút **`🔑 Đăng nhập lại bằng QR`** (1-click, giữ nguyên lịch sử SQLite) & **`↻ Kiểm tra lại`**.
   - **Desktop chuẩn:** System Tray ẩn khay (close-to-tray, hiện số tin chưa đọc), Windows Toast Notification, 2 chế độ CLI `--daemon` và `--import-media`.

---

### Tổng kết các năng lực đã triển khai xong ở Phase 3 + Phase 4

5. **`crates/zalo-daemon` & `deploy/` (VPS 24/7 Archiver + Docker Compose — 1 test pass):**
   - Tách riêng binary headless `zalorust-daemon` **0 phụ thuộc GUI/X11/OpenGL** (tương thích 100% `session.dat`, `config.toml`, `messages.db` với Desktop; hỗ trợ đọc biến môi trường `ZALORUST_*`).
   - Hỗ trợ `--login` (quét QR terminal lưu `session.dat` quyền `0600` rồi thoát), `--daemon` (hứng WS 24/7, dừng sạch khi `AuthRejected`, tự flush E2EE khi `SIGTERM`/`Ctrl+C`, cập nhật `/data/.heartbeat` cho Docker `HEALTHCHECK`), và `--import-media <dir>` (`--s3`, `--compress-webp`, `--webp-quality`, `--no-resume`, `--no-thumbs` + thanh tiến trình real-time).
   - Bộ triển khai sẵn trong `deploy/Dockerfile`, `deploy/docker-compose.yml` (kèm profile `minio` tự tạo bucket), `deploy/.env.example`, `deploy/README.md`.

6. **Nâng cấp `zalo-store`, `zalo-sync` & Desktop Auto-Sync E2EE:**
   - `zalo-store`: thêm bảng `pulled_deltas` (tránh tải lại các batch delta cũ khi đồng bộ định kỳ) và `import_checkpoints` (resume tức thì ở mức O(1) khi import kho 50–60GB bị ngắt giữa chừng), cùng `convert_image_to_webp`.
   - `zalo-sync`: thêm **OAuth2 PKCE (`oauth.rs`)**, **`OneDriveBlobStore` (`onedrive.rs`, Microsoft Graph v1.0 + chunked upload >4MB)**, **`GoogleDriveBlobStore` (`gdrive.rs`, Drive API v3 `drive.file` + resumable upload >4MB)**, và `AnyBlobStore` thống nhất 4 backend (`Local`, `OneDrive`, `GoogleDrive`, `S3`); nâng cấp `S3CompatibleStore::list_prefix` phân trang `ListObjectsV2`, `SyncEngine::pull_remote_messages` incremental O(new), và `import_folder_two_tier`.
   - `zalo-proto`: thêm **Pure-Rust iOS Phone Sync V2** (`sync_v2_crypto.rs` Curve25519 + Signal XEdDSA + HKDF + ChaCha20-Poly1305, `sync_v2.rs` Protobuf `Sync2.Conversation`/`Sync2.Message` + giải nén `ruzstd`/`gzip`/`zlib` + `cmd 590/591/601` + `/api/gid/decrypt`) và lịch sử phân trang (`/api/preloadconvers/get-last-msgs`, `/api/cm/getrecentv2`, `/api/cm/getoldv2`).
   - `zalo-desktop`: tổ chức lại Cài đặt thành **4 tab gọn gàng** (`🎨 Giao diện & Ứng dụng` với lưới 3 cột 11 theme đọc sách/dịu mắt, `☁ Kho E2EE & Đám mây` Google Drive/OneDrive 5TB/S3-R2, `📱 Đồng bộ Điện thoại` Pure-Rust Sync V2 kèm thanh tiến trình, `⬆ Cập nhật & Hệ thống`).

7. **Đóng gói Windows Release, Auto-Update SHA-256 & CI/CD (Phase 4):**
   - Nhúng multi-size `assets/zalorust.ico` + DPI-aware manifest qua `crates/zalo-desktop/build.rs` (`winresource`), tắt cửa sổ console đen trong bản release (`windows_subsystem = "windows"`, tự `AttachConsole` nếu truyền CLI flags).
   - `crates/zalo-desktop/src/updater.rs`: kiểm tra bản mới qua GitHub Releases API hoặc JSON manifest riêng, **bắt buộc xác thực SHA-256** trước khi chạy trình cài đặt `/SILENT /CLOSEAPPLICATIONS /RESTARTAPPLICATIONS`.
   - Đóng gói `packaging/windows/zalorust.iss` (Inno Setup không cần quyền Admin, cài vào `%LocalAppData%\Programs\ZaloRust`) + `packaging/windows/build-release.ps1` (build Portable `.zip` + Installer + `SHA256SUMS.txt`).
   - CI/CD GitHub Actions: `.github/workflows/ci.yml` và `.github/workflows/release.yml` (tự build Windows Installer + Portable ZIP + Linux daemon + `SHA256SUMS.txt` khi push tag `v*`).

---

## 2. Việc cần làm tiếp theo (Phase 5 — iOS SwiftUI)

1. Gắn `uniffi` vào `crates/zalo-ffi` sinh `ZaloCore.swift` + `XCFramework` (`aarch64-apple-ios`).
2. Dựng ứng dụng SwiftUI tối giản đồng bộ lịch sử E2EE & tải ảnh on-demand từ R2/VPS (giữ cache iPhone < 500MB).

---

## 4. Nguyên tắc kỹ thuật bắt buộc (giữ xuyên suốt mọi chat)
- Luôn ưu tiên **chất lượng cao nhất, ổn định, ít RAM/CPU, không phình ổ đĩa, an toàn tài khoản** (`TrafficPacer`, không spam reconnect khi bị đá ra, không lưu secret dạng plain text).
- **Tách lớp nghiêm ngặt:** `zalo-proto`, `zalo-store`, `zalo-sync` tuyệt đối không phụ thuộc UI/Win32 (`cargo check -p zalo-ffi` luôn phải pass).
- Mọi thay đổi đều phải vượt qua:
  - `cargo clippy --workspace --all-targets -- -D warnings` (0 warnings)
  - `cargo test --workspace` (100% pass)
  - `cargo check -p zalo-ffi`
- Khi kiểm tra chi tiết giao thức Zalo Web/PC, ưu tiên đối chiếu với chuẩn mã nguồn mở MIT/Apache-2.0 `ctdoteam1110/ctdozlite`.
- Lưu ý Rust 1.100.1 lint: dùng `Stroke::new(1.0_f32, ...)` và `.is_multiple_of(...)`.

---

## 5. Prompt mẫu để copy sang chat mới làm tiếp

```text
Đọc kỹ D:\APP\zalorust\ROADMAP.md và D:\APP\zalorust\Cargo.toml để nắm toàn bộ kiến trúc và tiến độ hiện tại của ZaloRust (đã xong Phase 2, 5 crate, 0 warning, 39/39 unit tests pass, `zalo-ffi` sạch).

Giữ nguyên toàn bộ nguyên tắc kỹ thuật trong ROADMAP.md (chất lượng cao nhất, ít RAM/CPU, không phình ổ đĩa, an toàn tài khoản, tách lớp sạch cho iOS `zalo-ffi`, mọi thay đổi đều 0 warning + test pass).

Mục tiêu phiên mới:
1. Nghiệm thu nhanh kết quả live test cuối Phase 2 (thanh báo hết phiên + QR 1-click, bong bóng Quote, Ctrl+V dán ảnh & gửi ảnh/file) và xử lý nếu còn lỗi nhỏ nào.
2. Sau khi chốt Phase 2, build release đo hiệu năng và triển khai tiếp **Phase 3** (VPS 24/7 Archiver Daemon + Docker Compose + nâng cấp `--import-media` resume đẩy thẳng S3 + auto-sync định kỳ) rồi **Phase 4** (Windows Installer + Auto-Update).

Hãy xác nhận đã nắm đầy đủ hiện trạng và hỏi mình kết quả test live bản mới nhất trước khi code tiếp.
```
