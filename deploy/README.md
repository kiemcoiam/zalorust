# Triển khai ZaloRust 24/7 Archiver Daemon trên VPS (Docker Compose)

Kiến trúc gọn nhẹ chỉ build riêng crate `zalo-daemon` (không kéo GUI/X11/OpenGL), tiêu thụ **~15–25 MB RAM** trên Linux VPS, tự hứng 100% tin nhắn + tải trước ảnh/tệp trước khi link Zalo hết hạn và mã hóa E2EE (XChaCha20-Poly1305) đẩy lên S3/MinIO/R2.

## 1. Chuẩn bị cấu hình

```bash
cd deploy
cp .env.example .env
nano .env   # Đặt ZALORUST_VAULT_PASS và thông số S3 / MinIO
```

## 2. Đăng nhập QR lần đầu (lưu `session.dat` quyền `0600`)

```bash
docker compose run --rm zalorust-daemon --login
```

Quét mã QR hiển thị trên terminal bằng app Zalo trên điện thoại và bấm **Đăng nhập**. Sau khi xong, lệnh sẽ tự lưu `/data/session.dat` và thoát.

## 3. Chạy 24/7 ở chế độ nền

- **Nếu dùng Cloudflare R2 / Backblaze B2 hoặc Vault cục bộ:**
  ```bash
  docker compose up -d
  ```
- **Nếu muốn tự host luôn MinIO S3 (60–500GB) ngay trên VPS:**
  ```bash
  # Đảm bảo trong .env đặt ZALORUST_USE_S3=1 và endpoint http://minio:9000
  docker compose --profile minio up -d
  ```

Xem log hoạt động & kiểm tra sức khỏe:
```bash
docker compose logs -f zalorust-daemon
docker stats zalorust-daemon --no-stream
```

## 4. Di cư kho ảnh/tệp ZaloPC cũ (50–60GB) với Resume & S3 2 tầng

Mount thư mục ảnh cũ vào `/import` trong `docker-compose.yml` rồi chạy:

```bash
docker compose run --rm zalorust-daemon \
  --import-media /import \
  --s3 \
  --compress-webp \
  --webp-quality 82
```

- **Hỗ trợ Resume:** Nếu bị ngắt mạng hoặc tắt giữa chừng, chạy lại đúng lệnh trên — các file đã xong sẽ tự động bỏ qua tức thì nhờ checkpoint SQLite.
- **Lọc trùng BLAKE3:** Ảnh gửi/chuyển tiếp trùng lặp chỉ mã hóa & lưu đúng 1 lần.
- **2 tầng tự động:** Ảnh được sinh thumbnail WebP gọn nhẹ đẩy lên tầng Nóng (`thumbs/`) và bản gốc (hoặc bản nén WebP nếu bật `--compress-webp`) đẩy lên tầng Lạnh (`media/`).

## 5. Bảo mật truy cập MinIO từ PC / iPhone

Trong `docker-compose.yml`, cổng `9000` (S3 API) và `9001` (Console) chỉ lắng nghe trên `127.0.0.1`. Hãy đưa ra Internet an toàn bằng **Cloudflare Tunnel** (`cloudflared`) hoặc mạng riêng **Tailscale**, tuyệt đối không mở trực tiếp cổng 9000 không TLS ra Internet công cộng.
