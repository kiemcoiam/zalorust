# ZaloBT — Bảo Thuận (formerly ZaloRust) — Tài liệu Bàn giao & Lộ trình

> **Cập nhật:** 2026-12-25  
> **Phiên bản mới nhất đã phát hành:** **ZaloBT — Bảo Thuận `v0.3.2`** (`https://github.com/kiemcoiam/zalorust/releases/tag/v0.3.2`)  
> **GitHub Repository:** `https://github.com/kiemcoiam/zalorust` (nhánh `main`, đã xác thực `gh` CLI tài khoản `kiemcoiam`)  
> **Workspace:** `D:\app\zalorust`  
> **Dữ liệu người dùng đang chạy live:** `%LOCALAPPDATA%\zalorust\ZaloRust\data\` (`messages.db`: ~362.800+ tin nhắn / 1.337+ hội thoại gồm 1.136 bạn bè, 201 nhóm, 453 sinh nhật; `session.dat` bọc DPAPI; `config.toml` đã kết nối Google Drive 5TB `ZaloRust_E2EE_Vault`, `media_cache`, `emoji_cache` — **TUYỆT ĐỐI KHÔNG xóa `messages.db` hoặc `D:\app\zalorust\test_data\messages.db`**)  
> **Toolchain:** `rustc 1.100.1` / `cargo 1.100.1` tại `%USERPROFILE%\.cargo\bin` (luôn prepend `$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"` trong PowerShell 5.1)

---

## 1. Trạng thái hiện tại — **Hoàn thành Phase 1 → Phase 4 & Chuỗi nâng cấp ZaloBT (`v0.1.0` → `v0.3.2`)**

- **Chất lượng kiểm thử mới nhất (6 crates):**
  - `cargo test --workspace`: **67/67 unit tests PASS** (`zalo-proto`: 37, `zalo-sync`: 11, `zalo-desktop`: 9, `zalo-store`: 9, `zalo-daemon`: 1), **0 warnings**
  - `cargo check -p zalo-ffi`: **PASS sạch** (`zalo-proto`, `zalo-store`, `zalo-sync` giữ nguyên **0 phụ thuộc** UI/Win32).
  - **Hiệu năng đo thực tế bản Release:** 0% CPU idle (toàn bộ Dashboard Bento 3 tầng, biểu đồ 7 ngày và Danh bạ `show_rows` vẽ tĩnh, không animation loop nền), RAM thấp, khởi động < 1ms SQLite WAL (`heal_duplicate_local_media` dùng Primary Key B-tree range scan).
  - **Phát hành tự động & Auto-Update SHA-256:** Đã nghiệm thu chạy thực tế thành công (`v0.1.1` → `v0.3.2`) qua GitHub Releases API (`https://api.github.com/repos/kiemcoiam/zalorust/releases/latest`), cài đặt im lặng bằng Inno Setup 6 (`ZaloBT-Setup-{version}-x86_64.exe`, giữ nguyên `AppId` và `%LocalAppData%\zalorust\ZaloRust\data`).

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
| `v0.2.5` | `e3b960f` | **Gộp 3 nút đỉnh Nav Rail thành 1 Avatar tròn**; mở app vào thẳng **Dashboard Bento 3 tầng sinh động** (bỏ Điều khiển nhanh; thêm biểu đồ 7 ngày tĩnh, Tin chưa đọc ưu tiên, Tệp gần đây, My Documents, banner Sinh nhật); tách tác vụ mạng nặng khỏi vòng lặp `worker.rs` + timeout S3/UI (hết treo tải nhóm); sửa thẻ Thiệp/Sinh nhật (`chat.ecard`); khôi phục `My Documents (Cloud của tôi)` qua `isOA=1`; **sửa lỗi thả cảm xúc HTTP 404** (đúng host `reaction-wpa.chat.zalo.me`) + **hiện thanh 6 cảm xúc ngay khi rê chuột vào tin nhắn**; thêm Quick Switcher `Ctrl+K` đa tab, tìm trong chat `Ctrl+F`, `Alt+1/2/3`, `Ctrl+B` thu gọn sidebar, lọc `@Nhắc tên`, chế độ Gọn/Thoải mái. |
| `v0.2.6` | `b77137e` | **Sửa gửi 1 ảnh thành 2 ảnh** (lấy `msgId` máy chủ & `client_id` thật + chống trùng lặp 2 chiều giữa `local_*` và WS echo trong SQLite, giữ nguyên `media_hash`/`thumb_hash`); **khóa chiều rộng khung Album (`album_grid_exact_width`)** để căn sát lề phải gọn đẹp. |
| `v0.2.7` | `a179c5e` | **Hotfix khởi động tức thì**: thay câu SQL dọn bản trùng $O(N^2)$ bằng `heal_duplicate_local_media()` dùng Primary Key B-tree range scan (`'local_' <= msg_id < 'local`'`) + index `idx_messages_thread_ts` (<1ms trên 362k tin nhắn). |
| `v0.3.0` | `080ae9a` | **Tab `👥 Danh bạ` mới (`Alt+3`)** (Bạn bè A–Z, Nhóm, Sinh nhật sắp tới + nút Đồng bộ danh bạ & Avatar); **sửa triệt để đồng bộ Avatar** (bỏ giới hạn 45 hội thoại đầu, tải lười theo viewport, tự bù avatar/tên/ngày sinh qua `getprofiles/v2`, tự tải lại nhóm thiếu avatar, nâng `http://`→`https://`, trần 2MB, retry khi lỗi mạng); thêm **⭐ Lưu tin nhắn thành Việc cần làm** trên Dashboard, **📝 Bản nháp tự động (Auto-Draft)** theo từng hội thoại, **🔵 Đánh dấu chưa đọc lại**. |
| `v0.3.1` | `d54443c` | **Đồng bộ trạng thái Đã đọc (Seen) 2 chiều giữa Máy tính & iPhone**: gửi `seenv2` (`/api/message/seenv2` & `/api/group/seenv2`) chạy ngầm khi mở/đọc tin trên desktop; bắt sự kiện WebSocket `seen`/`unread` (`cmd 502/504/522/524` + control `601/602/603`) và tự xóa chấm chưa đọc khi nhận tin vừa trả lời từ iPhone. |
| `v0.3.2` | `86d2115` | **Sửa lỗi trắng danh sách Bạn bè trong `👥 Danh bạ`** bằng virtualized **`ScrollArea::show_rows`** (mượt 60fps trên 1.136 bạn bè); **hiển thị `@tag` (Mention) nổi bật kiểu link** (in đậm, đổi màu, gạch chân khi hover, nhận tên tiếng Việt nhiều từ từ danh bạ, bỏ qua email, bấm vào mở thẳng chat 1-1). |

---

## 2. Kiến trúc 6 crates hiện tại

1. **`crates/zalo-proto`** (37 tests): Giao thức Zalo Web/PC thuần Rust (QR login, AES-CBC/GCM, ParamCipher v2, `TrafficPacer`, WebSocket nhị phân + con trỏ `lastActionId`, phát hiện phiên hết hạn/bị đá `3000`/`600`, chat 1-1/nhóm, quote, 6 reaction qua đúng host `reaction-wpa.chat.zalo.me` + incoming WS reaction, **đồng bộ Đã đọc 2 chiều `seenv2` + WS `502/504/522/524/601-603`**, thu hồi, xóa phía tôi, ghim, poll, sticker Củ Hành, upload ảnh/tệp multipart trả về `msgId`/`client_id`, `chat.ecard`/thiệp/sinh nhật, `get_user_profiles` (`getprofiles/v2`), `dob_md` danh bạ, cuộc gọi `sendBubbleMessage`, typing 2 chiều, `/api/social/profile/me-v2`, `/api/social/profile/lastOnline`, và **Pure-Rust iOS Phone Sync V2** Curve25519 + XEdDSA + ChaCha20-Poly1305 + zstd/gzip/zlib + Protobuf).
2. **`crates/zalo-store`** (9 tests): SQLite WAL (`busy_timeout=10000`, index `idx_messages_thread_ts`, `idx_messages_unsynced`, `idx_messages_sender_id`, `idx_messages_starred`) + FTS5 tiếng Việt không dấu + chống trùng lặp `local_*` vs WS echo 2 chiều + `heal_duplicate_local_media` (<1ms) + `list_threads_including` (luôn giữ My Documents) + `list_all_contacts` + `list_missing_avatar_uids` + `set_message_starred` / `mark_thread_unread` + truy vấn Dashboard 7 ngày / sinh nhật / tệp gần đây / thiệp gần đây + `LruMediaCache` + thumbnail WebP.
3. **`crates/zalo-sync`** (11 tests): Kho lưu trữ E2EE **Argon2id + XChaCha20-Poly1305** + khử trùng lặp BLAKE3 + timeout S3 rõ ràng (20s connect / 90s request), hỗ trợ 4 backend thống nhất (`AnyBlobStore`): **Google Drive 5TB**, **OneDrive 5TB**, **S3/Cloudflare R2/MinIO**, và **Local/NAS**.
4. **`crates/zalo-desktop`** (9 tests): Ứng dụng Windows PC `egui` mang thương hiệu **ZaloBT — Bảo Thuận** (Nav Rail 1 nút Avatar -> Dashboard + Chat + **Danh bạ `show_rows`** + Cài đặt; khởi động thẳng Dashboard Bento 3 tầng 0% CPU idle; tác vụ mạng nền tách luồng SQLite WAL riêng; hover hiện thanh 6 cảm xúc; `@tag` nổi bật bấm nhảy chat 1-1; Quick Switcher `Ctrl+K` toàn danh bạ; `Ctrl+F` tìm trong chat; `Alt+1/2/3/4`; `Ctrl+B` thu gọn sidebar; chế độ Gọn/Thoải mái; ⭐ Việc cần làm; 📝 Auto-Draft; 🔵 Đánh dấu chưa đọc; Auto-Update SHA-256).
5. **`crates/zalo-daemon`** (1 test) + `deploy/`: Binary headless 24/7 cho VPS + Docker Compose + `--import-media` resume.
6. **`crates/zalo-ffi`**: Lớp biên FFI sạch sẵn sàng cho iOS SwiftUI (`uniffi`), 0 phụ thuộc GUI/Win32.

---

## 3. Hạng mục ưu tiên cho phiên làm việc tiếp theo (Backlog)

1. **🔥 Ưu tiên #1 — Gõ `@` để tag thành viên trong ô soạn tin (Mention Autocomplete + gửi đúng chuẩn Zalo `mentions`):**
   - Hiện tại đã hiển thị `@tag` nổi bật & bấm mở chat 1-1, nhưng **chưa có popup gợi ý khi gõ `@` trong ô soạn tin** và chưa gửi kèm mảng `mentions` (`pos`, `len`, `uid`, `type`) lên Zalo API (`/api/group/mention` hoặc `mentions` trong `send_group_message`) để phía iPhone/người nhận hiện thông báo `@nhắc tên` thật.
   - Thiết kế: Khi gõ `@` trong nhóm, bật popup nhỏ ngay trên ô soạn tin liệt kê `@All (Tất cả)` + thành viên nhóm (lấy từ `getGroupInfo` / người gửi gần đây trong nhóm + danh bạ), lọc theo từ gõ sau `@`, chọn bằng `↑↓` + `Enter`/`Tab` (hoặc click), lưu danh sách `(uid, pos, len)` để gửi chuẩn Zalo mention payload.
2. **🔥 Ưu tiên #2 — Gõ `/` để chèn Tin nhắn mẫu / Gõ tắt nhanh (Quick Replies / Slash Commands):**
   - Khi gõ `/` ở đầu ô soạn tin, bật popup gợi ý các câu mẫu hay dùng (VD: `/stk`, `/dc`, `/baohang`, `/chao`...) chọn bằng `↑↓` + `Enter`/`Tab` để chèn nhanh.
   - Cho phép thêm/sửa/xóa danh sách gõ tắt ngay trong tab **Cài đặt** (lưu gọn trong `config.toml`, 0% CPU idle).
3. **Nghiệm thu nhanh `v0.3.2` trên máy người dùng:**
   - Kiểm tra tab `👥 Danh bạ` (1.136 bạn bè cuộn mượt), `@tag` nổi bật bấm mở chat 1-1, đồng bộ Đã đọc 2 chiều với iPhone (`v0.3.1`), và kiểm tra xem còn lỗi nhỏ nào với `seenv2` / WS `seen` thực tế từ iPhone không.
4. **Các nâng cấp tiếp theo (nếu cần):**
   - **Thư mục phân loại hội thoại (Chat Folders)** cục bộ (`Kho / Công việc`, `Khách hàng`, `Gia đình`).
   - **Khóa nhanh màn hình (`Ctrl+L` Privacy Lock)** khi rời bàn làm việc.
   - **Ghi nhớ mật khẩu Vault E2EE bằng Windows DPAPI** để tự mở khóa & đẩy nền lên Google Drive 5TB.
   - **Chế độ Chống thu hồi tin nhắn (Anti-Recall)** giữ bản gốc kèm nhãn nhỏ.
   - **Phát voice (`chat.voice`) inline** & lọc tìm kiếm FTS5 theo loại tệp/ngày.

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
Đọc kỹ D:\app\zalorust\ROADMAP.md và D:\app\zalorust\Cargo.toml để nắm toàn bộ kiến trúc, lịch sử phiên bản và hiện trạng của **ZaloBT — Bảo Thuận** (đã phát hành tới `v0.3.2` trên https://github.com/kiemcoiam/zalorust, 6 crates, 67/67 unit tests pass, 0 warning, `zalo-ffi` sạch, dữ liệu live ~362.800+ tin nhắn / 1.136 bạn bè / 201 nhóm).

Giữ nguyên toàn bộ nguyên tắc kỹ thuật trong ROADMAP.md (ưu tiên siêu nhẹ máy 0% CPU idle, ít RAM, không phình ổ đĩa, an toàn tài khoản, tách lớp sạch cho `zalo-ffi`, không bao giờ xóa `messages.db`, giữ nguyên `default_data_dir` & `AppId`, mọi thay đổi đều 0 warning + 100% test pass + phát hành GitHub Release để Auto-Update).

Mục tiêu phiên mới (ưu tiên ngay):
1. **Gõ `@` để tag thành viên trong ô soạn tin (Mention Autocomplete + gửi chuẩn Zalo mention payload):** popup gợi ý `@All` + thành viên nhóm khi gõ `@`, chọn bằng `↑↓` + `Enter`/`Tab` hoặc click, gửi đúng mảng `mentions` (`pos`, `len`, `uid`, `type`) lên Zalo để phía iPhone/người nhận hiện tag & nhận thông báo nhắc tên thật.
2. **Gõ `/` để chèn Tin nhắn mẫu / Gõ tắt nhanh (Quick Replies):** popup gợi ý khi gõ `/` đầu dòng (chọn bằng `↑↓` + `Enter`/`Tab`), kèm mục quản lý mẫu gõ tắt gọn nhẹ trong Cài đặt (`config.toml`).
3. Kiểm tra nhanh nếu có phản hồi live từ bản `v0.3.2` (Danh bạ `show_rows`, `@tag` bấm mở chat, đồng bộ Đã đọc 2 chiều với iPhone).

Hãy xác nhận đã nắm đầy đủ hiện trạng và bắt đầu lên kế hoạch gọn hoặc triển khai luôn 2 tính năng `@` và `/` cho bản `v0.3.3` nhé!
```
