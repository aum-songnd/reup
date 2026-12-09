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
     max_concurrent_processes = 1
     max_concurrent_uploads = 2
     max_downloaded_queue = 10
     max_ready_queue = 20
     schedule_on_facebook = true
     shutdown_timeout_secs = 15
     max_admitted_downloads = 0
     max_admitted_processes = 0
     max_admitted_uploads = 0

     [cache]
     max_cache_bytes = 10737418240
     min_free_disk_bytes = 5368709120
     ttl_hours = 48
     cleanup_interval_secs = 1800
     default_download_reserve_bytes = 209715200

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
     max_fps = 30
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

## 4. Độ ổn định & Phục hồi sự cố

- **Tùy chọn Chèn logo & Chỉ tải về**: Trên Web UI và Chrome Extension, có thể bật/tắt **Chèn logo Page** cho từng job (bật = encode `crf = 18` và giới hạn `max_fps = 30`; tắt = bỏ qua FFmpeg, dùng thẳng video gốc). Chế độ **Chỉ tải về máy (không lên lịch)** lưu trực tiếp file `.mp4` vào thư mục `downloads/`.
- **Chống trùng lịch với Facebook Page**: Khi lập lịch tự động, tool tự đọc cả lịch trong SQLite lẫn các bài đang lên lịch trực tiếp trên Facebook Page (`list_page_items`) để giữ khoảng cách tối thiểu theo chu kỳ khung giờ (~4 tiếng).
- **Kiểm soát tiếp nhận & hàng đợi**: Giới hạn số task được tiếp nhận riêng với số tiến trình tải/encode/upload thực sự chạy (`max_admitted_*` và `max_concurrent_*`), tính cả job đang xử lý vào giới hạn hàng đợi đầu ra (`max_downloaded_queue`, `max_ready_queue`). Job chờ cache do job khác xây không giữ slot thực thi.
- **Hủy job tức thì**: Hủy job đang chờ slot, chờ cache hoặc chờ retry sẽ thoát ngay lập tức, giải phóng slot, reservation và cache ref mà không làm hỏng job khác dùng chung cache.
- **Dự trữ dung lượng ổ cứng nguyên tử**: Kiểm tra và cấp phát reservation theo ổ đĩa thực tế, tự động điều chỉnh theo dung lượng đã ghi xuống đĩa để tránh cấp trùng; thiếu dung lượng sẽ tạm hoãn và tự tiếp tục khi trống chỗ.
- **Processed Cache theo nội dung gốc**: Tính SHA-256 streaming cho file gốc và đưa vào khóa processed cache cùng cấu hình xử lý và hash logo; xác minh nhanh qua metadata cache để tránh gọi `ffprobe` lặp lại khi nhiều Fanpage dùng chung video, đồng thời phân biệt rõ file hỏng với lỗi tạm thời của `ffprobe`.
- **Chống đăng trùng & nhất quán DB**: Lưu `fb_video_id`, phiên upload và trạng thái `fb_finish_attempted` vào SQLite trước bước `finish`; nếu mất phản hồi hoặc khởi động lại, job chuyển sang `verifying` để đối chiếu trạng thái trên Facebook trước khi cho phép thử lại.
- **Graceful Shutdown**: Khi nhận tín hiệu dừng (`Ctrl+C` / `SIGTERM`), ngừng nhận job mới, chờ các task đang chạy tối đa `shutdown_timeout_secs` giây rồi thu hồi cây tiến trình con (`yt-dlp`, `ffmpeg`) nếu quá hạn, giữ nguyên trạng thái phục hồi khi khởi động lại.
