# Đồng bộ dữ liệu giữa 2 máy (Ubuntu ↔ Windows) qua Google Drive

Hướng dẫn này dùng **`rclone`** để tự động đồng bộ thư mục `data/` (chứa database `reup.db`, avatar/logo từng Page trong `data/logos/`, cùng `douyin_cache.json` và các file `*_cookies.txt`) qua Google Drive khi bật/tắt `fb-reup`.

- **Không đồng bộ `downloads/`** để tránh nặng máy và tốn băng thông upload/download video qua Drive.
- Khi chuyển sang máy mới, các video chưa kịp đẩy lên Facebook sẽ tự được tải lại từ link gốc (`source_url`) và tiếp tục đăng/lên lịch bình thường.

---

## 1. Cài `rclone` & kết nối Google Drive (chỉ làm 1 lần trên mỗi máy)

### Trên Ubuntu
```bash
sudo apt update && sudo apt install -y rclone
rclone config
```

### Trên Windows
Mở PowerShell hoặc CMD:
```powershell
winget install Rclone.Rclone
rclone config
```
*(Sau khi cài xong, mở lại cửa sổ Terminal/CMD mới để nhận lệnh `rclone`.)*

### Các bước cấu hình trong `rclone config` (giống nhau trên cả 2 máy)
1. Chọn `n` (New remote)
2. Nhập tên remote là: **`gdrive`** *(bắt buộc đúng tên `gdrive`, hoặc đổi qua biến `RCLONE_DEST`)*
3. Chọn loại storage: tìm **`Google Drive`** (gõ `drive`)
4. `client_id` / `client_secret`: nhấn **Enter** để bỏ qua
5. `scope`: chọn **`1`** (Full access)
6. `service_account_file`: nhấn **Enter**
7. `Edit advanced config?`: chọn **`n`**
8. `Use web browser to automatically authenticate rclone with remote?`: chọn **`y`** → đăng nhập tài khoản Google Drive trên trình duyệt
9. `Configure this as a Shared Drive?`: chọn **`n`**
10. Chọn **`y`** để lưu và **`q`** để thoát.

Kiểm tra kết nối thành công:
```bash
rclone lsd gdrive:
```

---

## 2. Cách sử dụng hằng ngày

Các script `start.sh` / `stop.sh` (Ubuntu) và `start.bat` / `stop.bat` (Windows) đã tích hợp sẵn đồng bộ tự động:

- **Khi bật máy để chạy tool:**
  - Ubuntu: chạy `./start.sh` → tự tải bản `data/` mới nhất từ `gdrive:fb-reup/data` về rồi bật server.
  - Windows: bấm đúp `start.bat` → tự tải bản `data/` mới nhất từ `gdrive:fb-reup/data` về rồi bật server.
- **Trước khi tắt máy / chuyển sang máy kia:**
  - Ubuntu:
    - Chạy `./stop.sh`, **hoặc tắt nguồn / Restart Ubuntu trực tiếp** — `fb-reup.service` đã gắn `ExecStartPre` (`sync-drive.sh pull`) và `ExecStopPost` (`sync-drive.sh push`) với `TimeoutStopSec=30` nên tự đồng bộ khi hệ thống bật/tắt dịch vụ.
  - Windows:
    - Bấm đúp `stop.bat`, **hoặc chạy `install-autostart.bat` (1 lần)** để cài tự động chạy khi mở máy và đăng ký Task Scheduler (`FB-Reup-Shutdown-Sync` theo sự kiện Shutdown/Restart `EventID=1074`) tự đẩy `data/` lên Drive khi tắt máy.

> **Lưu ý quan trọng:**
> - **Luôn chạy `stop.sh` / `stop.bat` trước khi tắt máy** để database `reup.db` mới nhất được đẩy lên Drive.
> - Nếu chưa cài `rclone` hoặc chưa tạo remote `gdrive:`, các script vẫn chạy bình thường với dữ liệu local (không báo lỗi).
> - Có thể đổi thư mục đích trên Drive bằng biến môi trường `RCLONE_DEST` (mặc định: `gdrive:fb-reup/data`).

---

## 3. Hai file cấu hình cần có sẵn trên Windows (`config.toml` và `.env`)

Vì `rclone` chỉ đồng bộ thư mục `data/`, khi cài lần đầu trên máy Windows bạn nhớ copy 2 file này vào thư mục project (cạnh `start.bat`):

### 1) `.env`
Copy từ máy Ubuntu sang (hoặc tạo từ `.env.example`):
```env
FB_PAGE_ID=your_default_page_id
FB_PAGE_ACCESS_TOKEN=your_default_page_access_token
```

### 2) `config.toml`
Copy từ máy Ubuntu sang và **chỉnh lại `yt_dlp_path = "yt-dlp"`** (vì Windows không dùng đường dẫn `/home/...` của Ubuntu):
```toml
download_dir = "downloads"
db_path = "data/reup.db"
yt_dlp_path = "yt-dlp"
# Lưu ý: Douyin qua Chrome Extension sẽ tự đồng bộ vào data/douyin_cookies.txt và cache link MP4 vào data/douyin_cache.json
cookies_from_browser = "chrome"
caption_template = "{title}\n\nNguồn: {uploader} ({platform})"

[facebook]
api_version = "v21.0"
chunk_size_bytes = 10485760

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
strip_metadata = false
reencode = false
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
```

> **Lưu ý về cookie Chrome trên Windows:**
> Trên Windows, Chrome bản mới (127+) khóa file `Cookies` khi đang chạy và bật *App-Bound Encryption*, khiến `yt-dlp` không đọc trực tiếp được `cookies_from_browser = "chrome"`. Tuy nhiên, khi dùng **Chrome Extension (`FB Reup Studio`)**, extension đã tự động đồng bộ cookie sang `data/douyin_cookies.txt`, `data/instagram_cookies.txt`, `data/facebook_cookies.txt` (và lấy thẳng link MP4 từ tab khi cần) nên không cần xuất cookie thủ công. Nếu chạy CLI thuần không qua Extension, hãy dùng `cookies_from_browser = "firefox"` hoặc `cookies_file = "cookies.txt"`.
