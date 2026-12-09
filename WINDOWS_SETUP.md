# Hướng dẫn cài đặt & chạy FB Reup Studio trên Windows

Tài liệu này hướng dẫn từng bước từ lúc cài môi trường, cấu hình `.env` & `config.toml`, build file `.exe`, cho tới bật tự động chạy ngầm trên Windows.

---

## Bước 1: Cài đặt công cụ bắt buộc trên Windows

Mở **PowerShell** (hoặc **Terminal**) và cài 3 công cụ sau:

1. **Rust (`rustc` & `cargo` 1.75+)**:
   - Tải và chạy bộ cài `rustup-init.exe` tại: https://rustup.rs/
   - Hoặc cài qua `winget`:
     ```powershell
     winget install Rustlang.Rustup
     ```
   *(Nếu được hỏi về Visual Studio C++ Build Tools, chọn cài đặt kèm Desktop development with C++ để `cargo` biên dịch được trên Windows.)*

2. **yt-dlp** và **ffmpeg**:
   ```powershell
   winget install yt-dlp.yt-dlp
   winget install Gyan.FFmpeg
   ```

3. **Đóng và mở lại PowerShell mới** để Windows nhận `PATH`, rồi kiểm tra lại:
   ```powershell
   rustc --version
   cargo --version
   yt-dlp --version
   ffmpeg -version
   ```
   Cả 4 lệnh đều phải in ra phiên bản mà không báo lỗi.

---

## Bước 2: Chuẩn bị mã nguồn dự án trên Windows

Copy thư mục dự án `reup` sang máy Windows (ví dụ: `D:\reup` hoặc `C:\Users\<TenBan>\Desktop\reup`).

- **Không cần copy** thư mục `target\` (vì file biên dịch của Linux không chạy được trên Windows).
- **Nên giữ lại** (hoặc tạo mới ở Bước 3 & 4):
  - `.env`
  - `config.toml`
- **Tùy chọn**: nếu muốn mang theo toàn bộ hàng đợi cũ từ Ubuntu sang Windows, copy thêm `data\reup.db` và `downloads\`.
  > **Quan trọng:** Nếu copy `data\reup.db` sang Windows, **hãy tắt server ở máy Ubuntu** (`./stop.sh` hoặc `systemctl --user disable --now fb-reup.service`) để tránh 2 máy cùng đăng trùng bài lên 1 Fanpage và bị Facebook giới hạn tần suất (lỗi code `368`).

---

## Bước 3: Cấu hình file `.env`

Vào thư mục dự án trên Windows:

1. Nếu chưa có file `.env`, copy từ file mẫu:
   ```powershell
   Copy-Item .env.example .env
   ```
2. Mở file `.env` và điền đúng thông tin Fanpage:
   ```env
   # Facebook Page ID (lấy từ Page About hoặc Graph API Explorer)
   FB_PAGE_ID=123456789012345

   # Page Access Token có quyền pages_manage_posts, pages_read_engagement, publish_video
   FB_PAGE_ACCESS_TOKEN=your_page_access_token_here
   ```
   *(Nếu đã copy `.env` từ máy Ubuntu sang thì giữ nguyên, không cần sửa.)*

---

## Bước 4: Cấu hình file `config.toml`

1. Nếu chưa có `config.toml`, copy từ file mẫu:
   ```powershell
   Copy-Item config.example.toml config.toml
   ```
2. Mở `config.toml` và kiểm tra kỹ các mục sau (đặc biệt nếu bạn copy `config.toml` từ Ubuntu sang):

   ```toml
   # Thư mục lưu video tải về và database SQLite
   download_dir = "downloads"
   db_path = "data/reup.db"

   # BẮT BUỘC trên Windows: đổi thành "yt-dlp" (không dùng đường dẫn /home/... của Linux)
   yt_dlp_path = "yt-dlp"

   # Đọc cookie từ trình duyệt để tải video cần đăng nhập (chrome, edge, firefox...)
   # Lưu ý: Douyin qua Chrome Extension sẽ tự đồng bộ vào data/douyin_cookies.txt và cache link MP4 vào data/douyin_cache.json
   cookies_from_browser = "chrome"

   # Mẫu caption mặc định ({title}, {uploader}, {platform}, {url})
   caption_template = "{title}\n\nNguồn: {uploader} ({platform})"

   [facebook]
   api_version = "v21.0"
   chunk_size_bytes = 10485760

   [scheduler]
   # Khung giờ đăng tự động mỗi ngày (giờ máy Windows, định dạng HH:MM)
   slots = ["00:00", "04:00", "08:00", "12:00", "16:00", "20:00"]
   # Chu kỳ kiểm tra hàng đợi (giây)
   poll_interval_secs = 30
   # Tải trước video khi vào hàng đợi
   prefetch_downloads = true
   # Xóa file video local sau khi đăng/lên lịch thành công lên Facebook
   cleanup_after_upload = true
   # Số luồng tải song song mỗi video (yt-dlp -N)
   concurrent_fragments = 8
   # Số video tải cùng lúc
   max_concurrent_downloads = 3
   # Số video xử lý FFmpeg cùng lúc
   max_concurrent_processes = 1
   # Số video stream upload lên Facebook cùng lúc
   max_concurrent_uploads = 2
   # Giới hạn hàng đợi backpressure (đã tải / sẵn sàng)
   max_downloaded_queue = 10
   max_ready_queue = 20
   # Lên lịch thẳng lên mục "Đã lên lịch" của Fanpage Facebook
   schedule_on_facebook = true
   # Thời gian chờ tối đa (giây) để worker hoàn tất an toàn khi tắt tool trước khi thu hồi tiến trình con
   shutdown_timeout_secs = 15
   # Giới hạn số task tiếp nhận tối đa cho mỗi công đoạn (0 = tự động = 2x giới hạn thực thi)
   max_admitted_downloads = 0
   max_admitted_processes = 0
   max_admitted_uploads = 0

   [video_process]
   enabled = true
   ffmpeg_path = "ffmpeg"
   ffprobe_path = "ffprobe"
   strip_metadata = false
   # Tool tự động: không chỉnh sửa -> bỏ qua encode; có chỉnh sửa -> tự dùng GPU (NVENC/QSV/AMF) hoặc fallback CPU (libx264)
   crf = 18
   preset = "fast"
   speed = 1.0
   crop_percent = 0.0
   blur_frame = false
   blur_fg_scale = 0.92
   logo_path = ""
   use_page_avatar = true
   logo_scale = 0.12
   logo_position = "top-right"
   logo_opacity = 0.5
   logo_margin = 20
   # Giới hạn luồng CPU & số phiên encode GPU/CPU fallback đồng thời
   ffmpeg_threads = 0
   max_concurrent_gpu_encodes = 1
   max_concurrent_cpu_fallbacks = 1
   # Giới hạn FPS tối đa đầu ra (0 = giữ nguyên; 30 = hạ video 60fps xuống 30fps để nhẹ file và khớp chuẩn Facebook)
   max_fps = 30

   [cache]
   # Dung lượng cache dùng chung tối đa (bytes, mặc định 10 GB)
   max_cache_bytes = 10737418240
   # Dung lượng ổ cứng trống tối thiểu (bytes, mặc định 5 GB)
   min_free_disk_bytes = 5368709120
   # Thời gian giữ cache không sử dụng (giờ)
   ttl_hours = 48
   # Chu kỳ dọn cache (giây, mặc định 30 phút)
   cleanup_interval_secs = 1800
   # Dung lượng dự trữ mặc định khi tải video nếu thiếu metadata (bytes, mặc định 200 MiB)
   default_download_reserve_bytes = 209715200
   ```

   > **Lưu ý trên Windows:**
   > - **Tùy chọn Chèn logo & Chỉ tải về**: Trên Web UI và Chrome Extension, có thể tích/bỏ chọn **Chèn logo Page** cho từng video (tích chọn = encode với `crf = 18` & `max_fps = 30`; bỏ chọn = bỏ qua FFmpeg, dùng thẳng video gốc). Ngoài ra có chế độ **"Chỉ tải về máy (không lên lịch)"** để lưu file `.mp4` vào thư mục `downloads\`.
   > - **Chống trùng lịch với Facebook**: Khi xếp lịch tự động, tool tự kiểm tra cả lịch trong `reup.db` lẫn các bài đã hẹn sẵn trên Fanpage Facebook để giữ khoảng cách tối thiểu theo chu kỳ khung giờ (~4 tiếng).
   > - **Tổ chức cache & thư mục tạm**: Video gốc dùng chung lưu tại `data\cache\original\`, video đã encode dùng chung theo SHA-256 nội dung gốc + cấu hình + hash logo lưu tại `data\cache\processed\`, file tạm từng job nằm ở `data\temp\`. Các tham số Worker có thể chỉnh trực tiếp trên Web UI qua nút **⚙ Cấu hình Worker**.
   > - **GPU Encode trên Windows**: Nếu máy có card NVIDIA (`h264_nvenc`), Intel QuickSync (`h264_qsv`) hoặc AMD (`h264_amf`) được `ffmpeg` hỗ trợ, tool sẽ tự động dùng GPU khi có chỉnh sửa video và tự fallback sang CPU (`libx264`) nếu gặp lỗi; nếu không chỉnh sửa video (chỉ reup nguyên bản), bước encode được bỏ qua hoàn toàn.
   > - Nếu `yt_dlp_path` vẫn đang là `/home/songnd/.local/bin/yt-dlp` (do copy từ Ubuntu), **phải sửa thành** `yt_dlp_path = "yt-dlp"`.
   > - Trên Windows, Chrome bản mới (127+) khóa file `Cookies` và bật *App-Bound Encryption* nên `yt-dlp` không đọc trực tiếp được `cookies_from_browser = "chrome"`. Khi thao tác qua **Chrome Extension (`FB Reup Studio`)**, extension đã tự động đồng bộ cookie vào `data/*_cookies.txt` (Douyin, Instagram, Facebook) và tự lấy luồng MP4 trực tiếp từ tab khi cần. Nếu chạy CLI thuần không qua Extension, hãy dùng `cookies_from_browser = "firefox"` hoặc `cookies_file = "cookies.txt"`.

---

## Bước 5: Build file thực thi (`fb-reup.exe`)

Mở PowerShell tại thư mục dự án và chạy (chỉ cần làm 1 lần, hoặc khi có cập nhật code):

```powershell
cargo build --release
```

Sau khi build xong, file chạy sẽ nằm tại `target\release\fb-reup.exe`.

Kiểm tra nhanh kết nối Facebook Graph API:

```powershell
.\target\release\fb-reup.exe check-auth
```

Nếu hiện `Kết nối thành công!` kèm `Page Name` và `Page ID` là đã cấu hình đúng.

---

## Bước 6: Chạy server & bật tự động khởi động cùng Windows

Trong thư mục dự án đã có sẵn các file `.bat`:

- **Chạy thủ công**: bấm đúp **`start.bat`**
  - Tự chạy ngầm `fb-reup.exe ui --port 3000`, ghi log vào `data\fb-reup.log` và mở trình duyệt tại `http://127.0.0.1:3000`.
- **Tắt server**: bấm đúp **`stop.bat`**
- **Bật tự động chạy ngầm mỗi khi mở Windows**: bấm đúp **`install-autostart.bat`**
  - Tạo file `FB-Reup-Studio.vbs` trong `%APPDATA%\Microsoft\Windows\Start Menu\Programs\Startup` để tự chạy ngầm `fb-reup.exe ui --port 3000` (không hiện cửa sổ CMD) và mở Web UI ngay.
- **Gỡ tự động khởi động**: bấm đúp **`uninstall-autostart.bat`**

---

## Bước 7: Cài Chrome Extension (tùy chọn)

1. Mở Chrome trên Windows và vào `chrome://extensions/`
2. Bật **Developer mode** (góc trên bên phải)
3. Bấm **Load unpacked** → chọn thư mục `chrome-extension\` bên trong thư mục dự án.

---

## Thêm Fanpage mới & tạo Token vĩnh viễn

1. **Mở Meta Business Settings**:
   - Xem danh sách Trang & Page ID: https://business.facebook.com/settings/pages
   - Quản lý System Users (`reup-bot`) & tạo Token: https://business.facebook.com/settings/system-users
   - Trang chủ Cài đặt doanh nghiệp: https://business.facebook.com/settings
2. **Gán Page mới cho System User (`reup-bot`) & tạo Token**:
   - Vào **Trang** để thêm Fanpage mới vào Business (nếu chưa có) và lấy **Page ID**.
   - Vào **System Users** → chọn `reup-bot` → **Chỉ định tài sản (Assign Assets)** → **Trang (Pages)** → tích Page mới và bật **Toàn quyền kiểm soát**.
   - Bấm **Tạo mã thông báo mới (Generate New Token)** → chọn App → thời hạn **Never (Không bao giờ hết hạn)** → tích `pages_show_list`, `pages_read_engagement`, `pages_manage_posts`, `publish_video`.
3. **Thêm vào FB Reup Studio**:
   - Mở Web UI tại `http://127.0.0.1:3000` → mục **Quản lý nhiều Fanpage**.
   - Dán **Page ID** và **Access Token** vừa tạo rồi lưu (dữ liệu sẽ tự lưu vào `data\reup.db`).
   - Cuối ngày nhớ tắt bằng `stop.bat` (hoặc chạy `.\sync-drive.bat push`) để đẩy Page mới lên Google Drive cho máy Ubuntu dùng chung.

---

## Kiểm tra & xử lý sự cố nhanh

- **Xem log hoạt động của server & scheduler**:
  ```powershell
  Get-Content .\data\fb-reup.log -Tail 50 -Wait
  ```
- **Xem danh sách job trong hàng đợi**:
  ```powershell
  .\target\release\fb-reup.exe list
  ```
- **Lỗi `code=368` (giới hạn tần suất của Facebook)**:
  - Facebook đang tạm giới hạn tốc độ đăng/lên lịch của Fanpage. Scheduler sẽ tự động tạm nghỉ theo `Retry-After` (hoặc mặc định 15 phút) rồi thử lại, không cần thao tác thủ công.
- **Tự động phục hồi & bảo vệ chống đăng trùng**:
  - Lỗi mạng/upload tạm thời được tự động thử lại theo exponential backoff + jitter (tối đa 5 lần), giữ nguyên file đã tải/xử lý và phục hồi offset upload dở dang (`fb_upload_session`).
  - Nếu mất kết nối khi đang upload, job chuyển sang trạng thái `verifying` để xác minh với Facebook trước khi thử lại, tránh đăng trùng.
  - Nếu Token Fanpage hết hạn (`code=190`/`102`), tool tự tạm dừng riêng Fanpage đó (`paused`) để tránh lỗi hàng loạt; khi ổ cứng thấp hơn `min_free_disk_bytes`, worker tải/encode tự tạm dừng và tự tiếp tục khi đủ dung lượng.
- **Lockfile & Log rotation & Graceful Shutdown**:
  - Tool tạo `data\fb-reup.lock` để ngăn chạy trùng 2 instance trên cùng thư mục `data\`. Khi tắt bằng `stop.bat` hoặc `Ctrl+C`, server ngừng nhận job mới, chờ tối đa `shutdown_timeout_secs` (mặc định 15 giây) để worker hoàn tất sạch sẽ, và thu hồi cây tiến trình con (`taskkill /T /F` cho `yt-dlp`/`ffmpeg`) nếu quá hạn.
  - File log `data\fb-reup.log` tự xoay vòng sang `data\fb-reup.log.1` khi vượt quá 10 MB.
  - Có thể xem nhanh trạng thái tài nguyên, hàng đợi, cache hit/miss qua `http://127.0.0.1:3000/api/monitor`.
- **Chạy song song cả Ubuntu và Windows**:
  - Không dùng chung 1 `FB_PAGE_ID` trên cả 2 máy cùng lúc nếu cùng chia sẻ hàng đợi, tránh trùng bài và dính spam limit (`code=368`). Nếu muốn chạy cả 2 máy song song, mỗi máy nên cấu hình một `FB_PAGE_ID` riêng trong `.env`.
