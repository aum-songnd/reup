# fb-reup

Công cụ CLI & Web Dashboard viết bằng **Rust** giúp tự động phân tích link video (YouTube, TikTok, **Douyin**, Facebook, Instagram...), tải về bằng `yt-dlp` (hoặc tải MP4 trực tiếp cho Douyin), xử lý video qua `ffmpeg`, lưu hàng đợi vào SQLite và tự động lập lịch đăng lên **Facebook Fanpage** thông qua **Facebook Graph API** (Resumable Upload).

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
Xem hướng dẫn chi tiết từng bước tại [WINDOWS_SETUP.md](WINDOWS_SETUP.md), hoặc tóm tắt nhanh:
1. Cài **Rust** (`rustup-init.exe`), **yt-dlp** (`winget install yt-dlp.yt-dlp`), và **ffmpeg** (`winget install Gyan.FFmpeg`).
2. Copy `.env.example` thành `.env` và `config.example.toml` thành `config.toml` (điền Token + để `yt_dlp_path = "yt-dlp"`).
3. Build 1 lần: `cargo build --release` (tạo ra `target\release\fb-reup.exe`).
4. Bấm đúp **`start.bat`** để bật server & mở Web UI, bấm đúp **`stop.bat`** để tắt.
5. *(Tùy chọn)* Bấm đúp **`install-autostart.bat`** để Windows tự chạy ngầm server mỗi khi mở máy (không hiện cửa sổ đen), và **`uninstall-autostart.bat`** để gỡ bỏ.

### Đồng bộ giữa 2 máy (Ubuntu ↔ Windows) qua Google Drive
Xem hướng dẫn chi tiết tại [SYNC_DRIVE.md](SYNC_DRIVE.md) (đã tích hợp sẵn vào `start.sh` / `stop.sh` và `start.bat` / `stop.bat`).

### Chrome Extension
Load thư mục `chrome-extension/` vào `chrome://extensions/` (bật **Developer mode** → **Load unpacked**). Khi cập nhật code extension, bấm **Reload** trong `chrome://extensions/`.

## 2.1. Lấy nguồn từ Douyin & Cấu hình `config.toml` trên Ubuntu

Douyin chặn `yt-dlp` bằng `a_bogus` / 403 trên API web, nên luồng Douyin hoạt động kết hợp **Chrome Extension (`FB Reup Studio`) + Rust**:

1. **Cách dùng hàng ngày (Ubuntu & Windows):**
   - Mở video hoặc trang kênh Douyin (`douyin.com`) trên Chrome.
   - Bấm icon extension **FB Reup Studio**:
     - **Phân tích link**: tự động lấy metadata + link MP4 gốc trong ngữ cảnh tab Chrome, lưu vào `data/douyin_cache.json`, đồng thời mở thẳng Dashboard và tự điền/phân tích video đó.
     - **Reup ngay**: lấy link MP4 gốc và đẩy thẳng vào hàng đợi tải/đăng ngay.
     - **Quét tất cả Reels/Video đang mở trên tab này**: tự cuộn trang trong vùng danh sách video của kênh (`user-post-list` / `scroll-list`), gọi API nội bộ Douyin theo lô để cache sẵn link MP4 (`POST /api/douyin/cache-batch`), rồi mở Dashboard để chọn lịch đăng hàng loạt.
   - Extension cũng tự động đồng bộ cookie Douyin từ Chrome về `data/douyin_cookies.txt` (`POST /api/cookies/douyin`) để `yt-dlp` dùng khi cần fallback.

2. **Cấu hình `config.toml` khi cài trên Ubuntu:**
   - Copy từ file mẫu (`cp config.example.toml config.toml`) và kiểm tra các mục sau:
     ```toml
     download_dir = "downloads"
     db_path = "data/reup.db"
     yt_dlp_path = "yt-dlp"

     # Nếu dùng yt-dlp trực tiếp cho Instagram/Facebook/Douyin trên Ubuntu:
     # cookies_from_browser = "chrome"
     # Hoặc dùng file cookie do Extension tự đồng bộ:
     # cookies_file = "data/douyin_cookies.txt"

     [scheduler]
     slots = ["00:00", "04:00", "08:00", "12:00", "16:00", "20:00"]
     poll_interval_secs = 30
     prefetch_downloads = true
     cleanup_after_upload = true
     concurrent_fragments = 8
     max_concurrent_downloads = 3
     schedule_on_facebook = true

     [video_process]
     enabled = true
     ffmpeg_path = "ffmpeg"
     ffprobe_path = "ffprobe"
     strip_metadata = true
     reencode = true
     crf = 23
     preset = "fast"
     speed = 1.04
     crop_percent = 2.0
     blur_frame = true
     blur_fg_scale = 0.92
     logo_path = ""
     use_page_avatar = true
     logo_scale = 0.15
     logo_position = "top-right"
     logo_opacity = 0.85
     logo_margin = 20
     ```
   - Trên Ubuntu, đảm bảo đã cài `yt-dlp`, `ffmpeg`, `ffprobe` trong `PATH` (`sudo apt install ffmpeg` và cài `yt-dlp` bản mới nhất), rồi chạy `cargo build --release` và `./start.sh`.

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
