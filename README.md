# ZaloRust

Ứng dụng Zalo Desktop siêu nhẹ viết **100% bằng Rust** (`egui/eframe` — không Electron, không Node.js), tích hợp **chống mất tin nhắn E2EE 2 tầng** (Cloudflare R2 + VPS MinIO/Backblaze B2), **giới hạn cache ổ đĩa LRU**, và kiến trúc tách lõi sẵn sàng build **app iOS (SwiftUI)** sau này.

## 1. Cấu trúc Workspace

```text
zalorust/
├── crates/
│   ├── zalo-proto/    # Giao thức Zalo Web/PC (QR login, ParamCipher v2, AES-CBC/GCM, WebSocket) — thuần Rust, build được cho iOS
│   ├── zalo-store/    # SQLite WAL + tìm kiếm tiếng Việt không dấu FTS5 + LRU Cache BLAKE3 có trần dung lượng (mặc định 2GB)
│   ├── zalo-sync/     # Mã hóa E2EE (Argon2id + XChaCha20-Poly1305) + S3 SigV4 (R2 / B2 / VPS MinIO) + Importer lọc trùng 50-60GB
│   ├── zalo-ffi/      # Lớp lõi dùng chung (chuẩn bị gắn UniFFI -> SwiftUI cho iOS)
│   └── zalo-desktop/  # App Desktop egui + chế độ 24/7 VPS Archiver (--daemon) + tool gom ảnh cũ (--import-media)
```

## 2. Cách chạy nhanh

### Chạy ứng dụng Desktop (Windows/macOS/Linux)
```powershell
cargo run -p zalo-desktop --release
```

### Chạy chế độ Daemon 24/7 trên VPS (~15–20MB RAM)
Tự hứng 100% tin nhắn kể cả khi bạn tắt PC & điện thoại:
```bash
cargo run -p zalo-desktop --release -- --daemon
```

### Gom 50–60GB ảnh cũ của Zalo PC vào kho E2EE (lọc trùng BLAKE3)
```powershell
$env:ZALORUST_VAULT_PASS = "mat-khau-bi-mat-cua-ban"
cargo run -p zalo-desktop --release -- --import-media "$env:LOCALAPPDATA\ZaloPC"
```

## 3. Phân tích chi phí lưu trữ 100GB – 500GB (VPS sẵn có vs Cloudflare R2 vs Hybrid)

| Kiến trúc | 100 GB | 300 GB | 500 GB | Đánh giá |
| :--- | :---: | :---: | :---: | :--- |
| **Full Cloudflare R2** ($0.015/GB sau 10GB free, 0đ egress) | ~$1.35/tháng (~34k) | ~$4.35/tháng (~110k) | ~$7.35/tháng (~185k) | Siêu nhàn, không cần tự quản lý ổ đĩa, tốc độ về VN rất nhanh. |
| **Hybrid: R2 Free + VPS MinIO/RustFS** *(Khuyên dùng nếu VPS dư ổ đĩa)* | **0đ thêm** | **0đ thêm** *(hoặc mua Storage Box/Block Volume)* | ~$3.5/tháng *(Hetzner Storage Box 1TB)* | **Tầng nóng** (tin nhắn + thumbnail < 10GB) để **R2 Free**. **Tầng lạnh** (100GB+ ảnh gốc) để **MinIO/RustFS trên VPS** đi qua Cloudflare Tunnel/Tailscale. |
| **Hybrid: R2 Free + Backblaze B2** ($0.006/GB) | ~$0.54/tháng (~14k) | ~$1.74/tháng (~44k) | ~$2.94/tháng (~74k) | Rẻ hơn R2 2.5× nếu VPS của bạn không dư hàng trăm GB SSD. |

## 4. Lộ trình lên iOS (SwiftUI)
1. Thêm `uniffi` vào `crates/zalo-ffi` để sinh tự động `ZaloCore.swift` + `libzalo_ffi.a`.
2. Build cross-compile cho Apple Silicon iOS: `cargo build -p zalo-ffi --target aarch64-apple-ios --release`.
3. App SwiftUI trên iPhone dùng chung 100% `zalo-proto`, `zalo-store` và `zalo-sync` — đăng nhập cùng mật khẩu E2EE là đồng bộ đủ toàn bộ tin nhắn & ảnh 60GB+ mà chỉ chiếm ~500MB cache trên iPhone!
