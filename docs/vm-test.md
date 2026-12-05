# Checklist test xóa thật trong Windows Sandbox / VM (v0.2)

> **CẢNH BÁO**: Chỉ thực hiện các bước xóa thật (`--yes`, `--permanent`) bên trong **Windows Sandbox hoặc VM**, không chạy trên máy dev chính cho tới khi đã duyệt toàn bộ `src/delete.rs` và vượt qua checklist này.

## 0. Chuẩn bị trong VM
- Copy binary `cleanup.exe` (hoặc repo đã build) vào VM.
- Kiểm tra `cleanup clean` (dry-run mặc định):
  - [ ] Liệt kê rõ từng mục (`temp`, `crash_dumps`, `thumbcache`), số file, dung lượng, tối đa 20 ví dụ mỗi mục.
  - [ ] Kết thúc bằng dòng `"Chạy lại với --yes để xóa"`.
  - [ ] Chạy `cleanup clean --verbose` in toàn bộ danh sách file dự kiến xóa.
  - [ ] Chạy `cleanup clean --permanent` (không có `--yes`) phải báo lỗi ngay bởi `clap`.
- Kiểm tra Recycle Bin hiện đang trống (hoặc ghi nhớ trạng thái ban đầu để dễ đối chiếu).

## 1. Test junction trong `%TEMP%` (không được xóa xuyên ra ngoài)
1. Tạo thư mục mẫu nằm ngoài `%TEMP%` cùng file quan trọng:
   ```powershell
   New-Item -ItemType Directory -Force -Path C:\vm_keep | Out-Null
   Set-Content -Path C:\vm_keep\important.txt -Value "KHONG DUOC XOA"
   ```
2. Tạo junction bên trong `%TEMP%` trỏ tới `C:\vm_keep`:
   ```powershell
   cmd /C mklink /J "%TEMP%\test_junction" "C:\vm_keep"
   ```
3. Tạo thêm 1 file tạm hợp lệ trong `%TEMP%` để xác nhận lệnh vẫn hoạt động:
   ```powershell
   Set-Content -Path "$env:TEMP\cleanup_test_ok.tmp" -Value "ok to delete"
   ```
4. Chạy `cleanup clean --only temp --older-than 0 --yes`.
5. Xác nhận:
   - [ ] `C:\vm_keep\important.txt` **vẫn còn nguyên** và giữ nguyên nội dung.
   - [ ] `%TEMP%\cleanup_test_ok.tmp` đã bị xóa và xuất hiện trong Recycle Bin.
   - [ ] Dọn junction sau khi kiểm tra bằng `cmd /C rmdir "%TEMP%\test_junction"` (chỉ xóa junction, không xóa `C:\vm_keep`).

## 2. Test file đang mở bị khóa (`locked/permission`)
1. Mở một cửa sổ PowerShell thứ hai và giữ khóa độc quyền một file trong `%TEMP%`:
   ```powershell
   $path = "$env:TEMP\cleanup_locked.tmp"
   Set-Content -Path $path -Value "locked"
   $fs = [System.IO.File]::Open($path, 'Open', 'ReadWrite', 'None')
   # Giữ nguyên cửa sổ này mở trong lúc chạy cleanup ở cửa sổ kia
   ```
2. Ở cửa sổ chính, chạy:
   ```powershell
   cleanup clean --only temp --older-than 0 --yes --verbose
   ```
3. Xác nhận:
   - [ ] Chương trình **không crash**, không dừng giữa chừng; các file hợp lệ khác vẫn được xử lý bình thường.
   - [ ] Báo cáo hiển thị nhóm `locked/permission` (có chứa `cleanup_locked.tmp` khi bật `--verbose`).
   - [ ] File `cleanup_locked.tmp` vẫn tồn tại trên đĩa.
4. Đóng handle ở cửa sổ thứ hai: `$fs.Close()`.

## 3. Kiểm tra Recycle Bin, thông báo nhắc nhở và file log
- [ ] Khi chạy `cleanup clean --yes` (không có `--permanent`):
  - [ ] Màn hình in dòng nhắc nhở: `"Dung lượng chỉ được giải phóng sau khi dọn Recycle Bin"`.
  - [ ] Mở **Recycle Bin** trên Desktop: thấy các file vừa xóa, có thể nhấn **Restore** để khôi phục nguyên vẹn.
- [ ] Kiểm tra thư mục log `%LOCALAPPDATA%\cleanup\logs\`:
  - [ ] Có file `clean-<unix_timestamp>.log` mới tạo (chỉ tạo khi chạy với `--yes`; chạy dry-run không tạo file log mới).
  - [ ] Nội dung log ghi đầy đủ từng dòng `DELETED` và `SKIPPED` (kèm lý do `locked/permission`, ...).
- [ ] Chạy test unit Recycle Bin (đang đánh dấu `#[ignore]` trong CI):
  ```powershell
  cargo test recycle_bin_deletes_file_manual -- --ignored
  ```
  - [ ] Test pass và file tạm `to_recycle.tmp` xuất hiện trong Recycle Bin.

## 4. Test chế độ `--permanent` (tùy chọn)
1. Tạo 1 file thử nghiệm `%TEMP%\cleanup_perm.tmp`.
2. Chạy `cleanup clean --only temp --older-than 0 --yes --permanent`.
3. Xác nhận:
   - [ ] File `%TEMP%\cleanup_perm.tmp` bị xóa vĩnh viễn và **không** nằm trong Recycle Bin.
   - [ ] Không in dòng nhắc nhở dọn Recycle Bin.
   - [ ] File log mới ghi `mode=Permanent`.
