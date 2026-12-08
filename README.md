# fb-reup

Công cụ CLI viết bằng **Rust** giúp tự động phân tích link video (YouTube, TikTok, Facebook, Instagram...), tải về bằng `yt-dlp`, lưu hàng đợi vào SQLite và tự động lập lịch đăng lên **Facebook Fanpage** thông qua **Facebook Graph API** (Resumable Upload).

## 1. Yêu cầu hệ thống

- **Rust** (`rustc` & `cargo` 1.75+): cài đặt qua [rustup.rs](https://rustup.rs/)
- **yt-dlp**: dùng để phân tích metadata và tải video
- **ffmpeg**: có sẵn tại `/usr/bin/ffmpeg` (để `yt-dlp` ghép audio + video thành `.mp4`)
- **Facebook Page ID** và **Page Access Token** có quyền `pages_manage_posts`, `pages_read_engagement`, `publish_video`.

## 2. Cấu hình

1. Sao chép file mẫu:
   ```bash
   cp .env.example .env
   cp config.example.toml config.toml
   ```
2. Điền `FB_PAGE_ID` và `FB_PAGE_ACCESS_TOKEN` vào `.env`.
3. Chỉnh khung giờ đăng tự động (`slots`), mẫu caption (`caption_template`), hoặc thư mục tải về trong `config.toml`.

# Chạy nhanh bằng 1 click

### Trên Ubuntu / Linux
- Bật server & mở Web UI: `./start.sh`
- Tắt server: `./stop.sh`
- Bật/tắt tự động: `./toggle.sh`

### Trên Windows
1. Cài **Rust** (`rustup-init.exe`), **yt-dlp** (`winget install yt-dlp.yt-dlp`), và **ffmpeg** (`winget install Gyan.FFmpeg`).
2. Copy `.env.example` thành `.env` và `config.example.toml` thành `config.toml` (điền Token + để `yt_dlp_path = "yt-dlp"`).
3. Build 1 lần: `cargo build --release` (tạo ra `target\release\fb-reup.exe`).
4. Bấm đúp **`start.bat`** để bật server & mở Web UI, bấm đúp **`stop.bat`** để tắt.
5. *(Tùy chọn)* Bấm đúp **`install-autostart.bat`** để Windows tự chạy ngầm server mỗi khi mở máy (không hiện cửa sổ đen), và **`uninstall-autostart.bat`** để gỡ bỏ.

### Đồng bộ giữa 2 máy (Ubuntu ↔ Windows) qua Google Drive
Xem hướng dẫn chi tiết tại [SYNC_DRIVE.md](SYNC_DRIVE.md) (đã tích hợp sẵn vào `start.sh` / `stop.sh` và `start.bat` / `stop.bat`).

### Chrome Extension
Load thư mục `chrome-extension/` vào `chrome://extensions/` (bật **Developer mode** → **Load unpacked**).

## 3. Build & Sử dụng (CLI)

```bash
# Build bản release
cargo build --release

# Kiểm tra kết nối Facebook Fanpage
cargo run -- check-auth

# Phân tích nhanh 1 link video (xem tiêu đề, thời lượng, độ phân giải, caption gợi ý)
cargo run -- analyze "https://www.tiktok.com/@user/video/123456789"

# Thêm link vào hàng đợi (tự động xếp vào khung giờ trống tiếp theo trong config.toml)
cargo run -- add "https://www.youtube.com/watch?v=dQw4w9WgXcQ"

# Hoặc chỉ định giờ đăng & caption riêng
cargo run -- add "https://www.youtube.com/watch?v=dQw4w9WgXcQ" --at "20:30" --caption "Video hay mỗi ngày!"

# Xem danh sách hàng đợi
cargo run -- list

# Chạy scheduler tự động (tải trước video và tự đăng khi tới giờ)
cargo run -- run

# Đăng ngay một job theo ID
cargo run -- upload-now 1

# Thử lại job bị lỗi hoặc hủy job
cargo run -- retry 1 --at now
cargo run -- cancel 2
```
