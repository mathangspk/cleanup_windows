# Hướng dẫn sử dụng `cleanup large-files`

Lệnh `cleanup large-files` giúp kiểm kê nhanh các tệp kích thước lớn trên **ổ hệ thống** (`%SystemDrive%`, thường là `C:\`) và phân loại thành 4 nhóm để bạn tự đánh giá.

> **Chỉ đọc tuyệt đối:** Lệnh chỉ đọc metadata tệp, không mở nội dung tệp, không gọi chức năng xóa, không có cờ `--yes` và không thêm tệp phát hiện được vào `rules.toml` hay allowlist dọn tự động.

## 1. Cách dùng cơ bản

```powershell
# Quét toàn bộ ổ hệ thống (%SystemDrive%\), ngưỡng mặc định 512 MiB, tối đa 10 dòng/nhóm
cleanup large-files

# Quét một thư mục cụ thể trên ổ hệ thống với ngưỡng và số dòng tùy chỉnh
cleanup large-files --path C:\Users\ten --min-size 1GiB --top 20

# Xem chi tiết các đường dẫn bị bỏ qua (không đủ quyền, reparse, OneDrive...)
cleanup large-files --path C:\Users\ten --min-size 256MiB --verbose
```

### Tùy chọn
- `--path <DIR>`: thư mục tuyệt đối nằm trên chính ổ hệ thống (`%SystemDrive%`). Mặc định là gốc ổ hệ thống (vd `C:\`). Từ chối đường dẫn trên ổ khác (vd `D:\`, `G:\`, ổ mạng map chữ cái), đường dẫn tương đối, chứa `..`, UNC (`\\server\share`) hoặc thiết bị (`\\.\...`).
- `--min-size <SIZE>`: ngưỡng kích thước logic tối thiểu (mặc định `512MiB`). Hỗ trợ `B`, `KiB`, `MiB`, `GiB`, `TiB`, `KB`, `MB`, `GB`, `TB`; phải lớn hơn `0`.
- `--top <N>`: số tệp lớn nhất hiển thị cho **mỗi nhóm** (mặc định `10`, phải lớn hơn `0`). Báo cáo vẫn ghi tổng số tệp đạt ngưỡng của từng nhóm.
- `-v, --verbose`: liệt kê chi tiết các đường dẫn bị bỏ qua.
- Không nhận `--rules`, `--yes` hay `--permanent`.

## 2. Bốn nhóm phân loại & thứ tự ưu tiên

1. **Hệ thống / khôi phục — Nên giữ:** `pagefile.sys`, `hiberfil.sys`, `swapfile.sys`, `MEMORY.DMP`, `DumpStack.log.tmp`, vùng `%SystemRoot%` (bao gồm `Windows\WinSxS`, `Windows\Installer`, `Windows\Temp`), `Recovery`, `Boot`, `Windows.old`, `WindowsApps`. Luôn có ưu tiên cao nhất (ví dụ video/ZIP/MSI trong `C:\Windows\...` không bao giờ bị xếp sang nhóm xem xét dọn).
2. **Dữ liệu do ứng dụng quản lý:** ảnh đĩa máy ảo/container (`.vhdx`, `.vhd`, `.vmdk`, `.vdi`, `.qcow2`, ...), cơ sở dữ liệu (`.mdf`, `.ldf`, `.sqlite`, `.db`, ...), mô hình AI/ML (`.gguf`, `.safetensors`, `.onnx`, ...), kho thư (`.pst`, `.ost`) — kể cả khi đặt trong `%TEMP%` — và vùng `Program Files`, `Program Files (x86)`, `ProgramData`, `AppData`, thư mục công cụ phát triển (`.docker`, `.cargo`, `node_modules`, ...).
3. **Có thể xem xét thủ công:** chỉ áp dụng ngoài nhóm 1 & 2, gồm:
   - Bộ cài rời trong `Downloads`/`Desktop` (`.exe`, `.msi`, `.msix`, ...), ảnh đĩa cài đặt `.iso`, tệp nén (`.zip`, `.7z`, `.rar`, ...), video/media lớn (`.mp4`, `.mkv`, ...).
   - **Ngoại lệ hẹp cho `%TEMP%` mặc định:** tệp thường nằm trong `%TEMP%` (khi `%TEMP%` hợp lệ, nằm trên ổ hệ thống, không đi qua reparse và không trỏ vào vùng cấm) có thời gian sửa cuối xác minh được **đủ 24 giờ** sẽ được xếp vào nhóm này với lý do cụ thể. Tệp `%TEMP%` mới sửa (< 24 giờ) hoặc không xác minh được tuổi không được gợi ý dọn.
4. **Chưa rõ:** các tệp còn lại khi thiếu căn cứ phân loại từ đường dẫn/đuôi tệp.

## 3. Giới hạn cần lưu ý

- **Kích thước logic (logical size):** chỉ đọc `Metadata::len()`, không đo dung lượng chiếm đĩa thực tế (file nén NTFS, file sparse hoặc hard link như trong `WinSxS` có thể chiếm ít chỗ hơn trên đĩa) và **không cộng tổng dung lượng chắc chắn thu hồi**.
- **Không kiểm tra handle đang mở:** việc không có thông tin tiến trình giữ tệp **không** đồng nghĩa tệp đang rảnh hoặc an toàn để xóa.
- **Bỏ qua trước khi mở thư mục:** mọi symlink, junction, mount point, cloud placeholder (`offline`/`recall`), thư mục OneDrive (`%OneDrive*`), `$Recycle.Bin` và `System Volume Information` đều bị loại bỏ trước khi gọi `read_dir`.
- **Không cần quyền admin:** các thư mục bị từ chối quyền được đếm và bỏ qua êm ái, không làm dừng chương trình. Nhấn `Ctrl+C` để dừng quét bất kỳ lúc nào (an toàn vì chỉ đọc).
