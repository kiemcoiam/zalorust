# ZaloBT — Bảo Thuận (formerly ZaloRust) — Tài liệu Bàn giao & Lộ trình

> **Cập nhật:** 2026-12-24  
> **Phiên bản mới nhất đã phát hành:** **ZaloBT — Bảo Thuận `v0.2.4`** (`https://github.com/kiemcoiam/zalorust/releases/tag/v0.2.4`)  
> **GitHub Repository:** `https://github.com/kiemcoiam/zalorust` (nhánh `main`, đã xác thực `gh` CLI tài khoản `kiemcoiam`)  
> **Workspace:** `D:\app\zalorust`  
> **Dữ liệu người dùng đang chạy live:** `%LOCALAPPDATA%\zalorust\ZaloRust\data\` (`messages.db`: ~362.800 tin nhắn / 1.258 hội thoại, `session.dat` bọc DPAPI, `config.toml` đã kết nối Google Drive 5TB `ZaloRust_E2EE_Vault`, `media_cache`, `emoji_cache` — **TUYỆT ĐỐI KHÔNG xóa `messages.db` hoặc `D:\app\zalorust\test_data\messages.db`**)  
> **Toolchain:** `rustc 1.100.1` / `cargo 1.100.1` tại `%USERPROFILE%\.cargo\bin` (luôn prepend `$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"` trong PowerShell 5.1)

---

## 1. Trạng thái hiện tại — **Hoàn thành Phase 1 → Phase 4 & Chuỗi nâng cấp ZaloBT (`v0.1.0` → `v0.2.4`)**

- **Chất lượng kiểm thử mới nhất (6 crates):**
  - `cargo clippy --workspace --all-targets -- -D warnings`: **0 warnings**
  - `cargo test --workspace`: **58/58 unit tests PASS** (`zalo-proto`: 33, `zalo-sync`: 11, `zalo-desktop`: 7, `zalo-store`: 6, `zalo-daemon`: 1)
  - `cargo check -p zalo-ffi`: **PASS sạch** (`zalo-proto`, `zalo-store`, `zalo-sync` giữ nguyên **0 phụ thuộc** UI/Win32).
  - **Hiệu năng đo thực tế bản Release:** RAM idle chỉ **~15–88 MB** ngay cả khi giữ **362.800+ tin nhắn** trong SQLite WAL + FTS5; khởi động < 2.5s CPU.
  - **Phát hành tự động & Auto-Update SHA-256:** Đã nghiệm thu chạy thực tế thành công (`v0.1.1` → `v0.2.4`) qua GitHub Releases API (`https://api.github.com/repos/kiemcoiam/zalorust/releases/latest`), cài đặt im lặng bằng Inno Setup 6 (`ZaloBT-Setup-{version}-x86_64.exe`, giữ nguyên `AppId` và `%LocalAppData%\zalorust\ZaloRust\data` nên không bao giờ mất dữ liệu/phiên/Google Drive).

### Lịch sử các phiên bản đã phát hành & nghiệm thu

| Phiên bản | Commit | Nội dung chính |
|---|---|---|
| `v0.1.1` | `39f7954` | Sửa bong bóng cuộc gọi (`sendBubbleMessage` → `📞 Cuộc gọi thoại/video`), trạng thái "Đang soạn tin..." 2 chiều, sửa lỗi Sync V2 `err=999` (dùng đúng raw `globalId`), bật mặc định Auto-Update GitHub. |
| `v0.1.2` | `83f936b` | `insert_messages_batch` 1-transaction nhanh hơn 300 lần, gửi `cmd 592` đánh thức iPhone, tự cứu kẹt 25s (hết đứng 36%). |
| `v0.1.3` | `bc90aad` | Chia lô 25 ID cho `/api/gid/decrypt`, `fetch_profiles_and_global_ids`, sửa căn trái/phải 1-1 & tự phục hồi người gửi trên 158k tin, kéo mới nhất trước. |
| `v0.1.4` | `919b3a6` | Xóa sạch tin cũ ngay khi đổi hội thoại (`select_thread`), chống lẫn nội dung giữa các tab chat, ưu tiên `cmd_rx` (`biased;`), tự căn lề 1-1 đồng bộ <50ms lúc khởi động. |
| `v0.1.5` | `f18a4f5` | Preview cột trái chuẩn Zalo PC (`Tên: nội dung` / `Bạn: nội dung`), nhận cảm xúc real-time qua WS (`reacts`/`reactGroups`/`chat.reaction`), tách khoảng cách badge chưa đọc. |
| `v0.2.0` | `9d5bc1f` | Đổi thương hiệu sang **ZaloBT**, icon 5 cỡ `BT` Teal→Indigo (`assets/zalorust.ico`), 2 theme độc quyền (`✨ ZaloBT Signature`, `🌙 ZaloBT Đêm Mực`), chọn 7 màu nhấn cá nhân, khẩu hiệu riêng, huy hiệu `BT` trên Nav Rail. |
| `v0.2.1` | `c873d27` | Thêm index `idx_messages_sender_id` + sửa bước chuẩn hóa người gửi (hết treo 3 phút khởi động làm đơ nút Đồng bộ điện thoại), emoji màu Twemoji PNG ngay trên tên hội thoại (`Em💕`) & preview, chỉ hiện preview cảm xúc khi có người thả vào tin của chính mình, thêm nút `⚡ Tải nhanh tin mới (Zalo Cloud)`. |
| `v0.2.2` | `f51c3cd` | Phân trang khám phá hội thoại Sync V2 (tối đa 6 trang), **luôn gộp toàn bộ danh bạ bạn bè & nhóm** (sửa thiếu các chat 1-1 như `Duc Huynh`), đồng bộ 3 tầng siêu tốc (`30 tin mới nhất` → `90 ngày` → `cũ hơn`), thêm nút 1-click **`📱 Đồng bộ iPhone`** ngay trong từng khung chat + menu chuột phải, thêm `PRAGMA busy_timeout = 10000` & Windows Named Mutex chống vĩnh viễn `database is locked`. |
| `v0.2.3` | `3a5b0e5` | **Dashboard cá nhân `ZaloBT — Bảo Thuận`** dạng Bento hiện đại (Hero Banner, 4 thẻ KPI, biểu đồ Top 6 hội thoại sôi nổi nhất bấm mở chat ngay, Điều khiển nhanh), tự tải tên thật & ảnh đại diện thật (`/api/social/profile/me-v2` — hết vòng tròn số `15`), hiển thị **trạng thái Online / Truy cập gần nhất** của người bên kia (`/api/social/profile/lastOnline`, chấm xanh lá trên avatar + tự làm mới mỗi 45s). |
| `v0.2.4` | `56a8ca6` | **Ctrl+V / Kéo thả / Chọn nhiều ảnh & tệp chuẩn Zalo PC:** luôn xếp vào khay đính kèm xem trước trên ô soạn tin, chờ nhấn **Enter** hoặc bấm **Gửi** (không tự gửi luôn). **Album ảnh lưới chuẩn Zalo PC:** tự gom 2–12 ảnh gửi liên tiếp thành lưới 2×2 / 3 cột cắt vuông căn tâm không méo, bấm từng ảnh mở Lightbox lướt cả album. |

---

## 2. Kiến trúc 6 crates hiện tại

1. **`crates/zalo-proto`** (33 tests): Giao thức Zalo Web/PC thuần Rust (QR login, AES-CBC/GCM, ParamCipher v2, `TrafficPacer`, WebSocket nhị phân + con trỏ `lastActionId`, phát hiện phiên hết hạn/bị đá `3000`/`600`, chat 1-1/nhóm, quote, 6 reaction + incoming WS reaction, thu hồi, xóa phía tôi, ghim, poll, sticker Củ Hành, upload ảnh/tệp multipart, cuộc gọi `sendBubbleMessage`, typing 2 chiều, `/api/social/profile/me-v2`, `/api/social/profile/lastOnline`, và **Pure-Rust iOS Phone Sync V2** Curve25519 + XEdDSA + ChaCha20-Poly1305 + zstd/gzip/zlib + Protobuf).
2. **`crates/zalo-store`** (6 tests): SQLite WAL (`busy_timeout=10000`, index `idx_messages_thread_ts`, `idx_messages_unsynced`, `idx_messages_sender_id`) + FTS5 tiếng Việt không dấu + `insert_messages_batch` + `repair_synced_senders` + `LruMediaCache` (trần 2GB mặc định) + thumbnail WebP + truy vấn Dashboard (`top_threads_by_message_count`, `count_messages_since`, `media_vault_breakdown`).
3. **`crates/zalo-sync`** (11 tests): Kho lưu trữ E2EE **Argon2id + XChaCha20-Poly1305** + khử trùng lặp BLAKE3, hỗ trợ 4 backend thống nhất (`AnyBlobStore`): **Google Drive 5TB** (OAuth2 PKCE + resumable upload), **OneDrive 5TB**, **S3/Cloudflare R2/MinIO**, và **Local/NAS**.
4. **`crates/zalo-desktop`** (7 tests): Ứng dụng Windows PC `egui` mang thương hiệu **ZaloBT — Bảo Thuận** (single-instance Windows Named Mutex, System Tray, Toast, DPAPI, 13 theme dịu mắt + 7 màu nhấn, Dashboard Bento, Twemoji màu PNG, khay đính kèm nhiều ảnh/tệp chờ Enter, Album ảnh lưới, Lightbox, Phone Sync V2 toàn bộ & từng hội thoại, Auto-Update SHA-256).
5. **`crates/zalo-daemon`** (1 test) + `deploy/`: Binary headless 24/7 cho VPS + Docker Compose + `--import-media` resume.
6. **`crates/zalo-ffi`**: Lớp biên FFI sạch sẵn sàng cho iOS SwiftUI (`uniffi`), 0 phụ thuộc GUI/Win32.

---

## 3. Hạng mục gợi ý cho phiên làm việc tiếp theo (Backlog ưu tiên)

1. **Nghiệm thu nhanh `v0.2.4` trên máy người dùng:**
   - Kiểm tra **Ctrl+V / kéo thả nhiều ảnh & tệp** (xếp khay chờ Enter), **Album ảnh lưới**, **Dashboard ZaloBT — Bảo Thuận**, **chấm Online 1-1**, và **đồng bộ `Duc Huynh`** bằng nút `📱 Đồng bộ iPhone`.
2. **Nâng cấp Kho E2EE Google Drive 5TB cho trải nghiệm "bật máy là tự sao lưu":**
   - Tùy chọn **"Ghi nhớ mật khẩu Vault an toàn bằng Windows DPAPI"** (tự mở khóa Vault mỗi khi mở app, khỏi phải nhập lại mật khẩu sau mỗi lần cập nhật — hiện mới có `85` tin & `21` media lên Drive, còn `~362.700` tin & `124` media đang chờ đẩy).
   - Chạy `run_full_vault_sync` ở nền bất đồng bộ (spawned task + chia lô nhỏ ~2.000 tin/nhịp) để đẩy lần đầu 362k tin lên Google Drive 5TB mà **không bao giờ làm chậm UI hay luồng chat**.
3. **Chế độ Chống thu hồi tin nhắn (Anti-Recall hiển thị đẹp):**
   - Khi đối phương thu hồi tin nhắn mới đến lúc ZaloBT đang online, tự gắn nhãn nhỏ `🚫 Đối phương đã thu hồi (bản gốc vẫn được lưu)` lên đúng bong bóng gốc mà vẫn giữ nguyên chữ/ảnh cũ để xem lại.
4. **Hỗ trợ hiển thị ảnh/video & tinh chỉnh UX theo phản hồi thực tế:**
   - Phát voice / preview video inline tốt hơn, tìm kiếm trong hội thoại hiện tại, gửi nhóm nhiều ảnh song song mượt hơn.
5. **Tùy chọn mở rộng sau này:** Triển khai `zalo-daemon` 24/7 trên VPS (để tắt laptop cả tháng vẫn hứng đủ tin & ảnh trước khi link Zalo hết hạn) hoặc Phase 5 iOS SwiftUI nếu cần.

---

## 4. Nguyên tắc kỹ thuật bắt buộc (giữ xuyên suốt mọi chat)

- Luôn ưu tiên **chất lượng cao nhất, ổn định, ít RAM/CPU (~15–90MB), không phình ổ đĩa, an toàn tài khoản** (`TrafficPacer`, không spam reconnect, mọi secret & session bọc Windows DPAPI).
- **Tuyệt đối không xóa** `%LOCALAPPDATA%\zalorust\ZaloRust\data\messages.db` và `D:\app\zalorust\test_data\messages.db`.
- **Giữ nguyên đường dẫn dữ liệu** `ProjectDirs::from("vn", "zalorust", "ZaloRust")` và Inno Setup `AppId={{8E92D4A1-6C5F-4A2B-9E38-7B1F4D2A0C91}}` để mọi bản cập nhật ZaloBT giữ nguyên 100% dữ liệu/phiên/Google Drive.
- **Tách lớp nghiêm ngặt:** `zalo-proto`, `zalo-store`, `zalo-sync` không phụ thuộc UI/Win32 (`cargo check -p zalo-ffi` luôn phải pass).
- Mọi thay đổi trước khi phát hành phải vượt qua:
  - `cargo clippy --workspace --all-targets -- -D warnings` (0 warnings)
  - `cargo test --workspace` (100% pass)
  - `cargo check -p zalo-ffi`
- **PowerShell 5.1 & GitHub Release:** luôn prepend `$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"`, không dùng `&&`/`||`, dùng `--notes-file` UTF-8 cho `gh release create`, và kiểm tra `git status` đảm bảo không bao giờ đẩy `test_data/`, `dist/`, `target/`, `config.toml`, `session.dat`, `messages.db` lên repo public `kiemcoiam/zalorust`.
- Lưu ý Rust `1.100.1`: dùng `Stroke::new(1.0_f32, ...)`, `.is_multiple_of(...)`, và tránh `collapsible_if`.

---

## 5. Prompt mẫu để copy sang chat mới làm tiếp

```text
Đọc kỹ D:\app\zalorust\ROADMAP.md và D:\app\zalorust\Cargo.toml để nắm toàn bộ kiến trúc, lịch sử phiên bản và hiện trạng của **ZaloBT — Bảo Thuận** (đã phát hành tới `v0.2.4` trên https://github.com/kiemcoiam/zalorust, 6 crates, 0 warning clippy, 58/58 unit tests pass, `zalo-ffi` sạch, dữ liệu live ~362.800 tin nhắn / 1.258 hội thoại, đã kết nối Google Drive 5TB).

Giữ nguyên toàn bộ nguyên tắc kỹ thuật trong ROADMAP.md (chất lượng cao nhất, ít RAM/CPU, không phình ổ đĩa, an toàn tài khoản, tách lớp sạch cho `zalo-ffi`, không bao giờ xóa `messages.db`, giữ nguyên `default_data_dir` & `AppId`, mọi thay đổi đều 0 warning + 100% test pass + phát hành GitHub Release để Auto-Update).

Mục tiêu phiên mới:
1. Nghiệm thu nhanh kết quả live test **ZaloBT — Bảo Thuận v0.2.4** (khay đính kèm Ctrl+V chờ Enter, Album ảnh lưới, Dashboard Bảo Thuận, trạng thái Online 1-1, đồng bộ iPhone cho `Duc Huynh`) và xử lý nếu còn điểm nhỏ nào.
2. Tiếp tục các nâng cấp ưu tiên tiếp theo theo nhu cầu của mình (gợi ý sẵn trong mục 3 của ROADMAP.md: ghi nhớ khóa Vault E2EE bằng DPAPI + đẩy nền bất đồng bộ lên Google Drive 5TB, chống thu hồi giữ bản gốc có nhãn, tối ưu UX/media).

Hãy xác nhận đã nắm đầy đủ hiện trạng và hỏi mình kết quả test live bản `v0.2.4` + muốn ưu tiên làm phần nào trước nhé.
```
