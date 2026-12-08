# Đồng bộ dữ liệu giữa 2 máy (Ubuntu ↔ Windows) qua Google Drive

Hướng dẫn này dùng **`rclone`** để tự động đồng bộ thư mục `data/` (chứa database `reup.db` và avatar/logo từng Page trong `data/logos/`) qua Google Drive khi bật/tắt `fb-reup`.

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
