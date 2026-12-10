# Checklist test xóa thật trong Windows Sandbox / VM (v0.2 – v0.3)

Chỉ thử chuyển file vào Thùng rác hoặc xóa file theo checklist này trong Windows Sandbox hoặc VM.

## Dọn tương tác

1. Trên VM, chuẩn bị hai file tạm cũ để chọn, một file tạm cũ để giữ, một file mới, và một junction trỏ đến thư mục khác bên trong VM.
2. Mở Command Prompt trên desktop của VM và chạy `cleanup.exe clean --interactive --only temp`. Kiểm tra bảng chỉ liệt kê ba file đủ tuổi.
3. Nhập số của hai file cần dọn, xem đường dẫn, rồi nhấn Enter ở ô xác nhận. Kiểm tra toàn bộ file vẫn còn.
4. Chọn lại hai file và gõ `yes`. Kiểm tra hai file có mặt trong Thùng rác. Kiểm tra file giữ lại, file mới, thư mục cha và file đích của junction còn nguyên.
5. Kiểm tra menu cập nhật danh sách, dung lượng ổ trống trước và sau, và log ghi đúng hai file. Chạy lại lệnh với stdin chuyển hướng để kiểm tra chương trình từ chối.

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

## 5. Test Rules TOML & CLI (v0.3)
- [ ] Chạy `cleanup rules`:
  - [ ] In dòng `Đang dùng rules: mặc định (nhúng sẵn)` (nếu chưa có `%APPDATA%\cleanup\rules.toml`).
  - [ ] Liệt kê đủ 5 rule mặc định: `temp`, `crash_dumps`, `thumbcache`, `chrome_cache`, `edge_cache`, kèm các đường dẫn sau khi mở rộng và trạng thái.
- [ ] Xuất bộ mặc định giữ nguyên UTF-8 (dùng `cmd /c` vì toán tử `>` của Windows PowerShell 5.1 tạo UTF-16 LE):
  ```powershell
  cmd /c "cleanup rules --dump-default > C:\vm_rules.toml"
  ```
  - [ ] File `C:\vm_rules.toml` là TOML UTF-8 thuần (không có dòng tiêu đề thừa).
  - [ ] Chạy `cleanup rules --check C:\vm_rules.toml` báo hợp lệ và exit code = 0.
- [ ] Thử sửa `C:\vm_rules.toml` thành rule lỗi (ví dụ thêm field lạ hoặc trỏ vào `C:\`):
  - [ ] `cleanup rules --check C:\vm_rules.toml` báo lỗi kèm `id` của rule và exit code khác 0.
- [ ] Chạy `cleanup scan --only edge_cache` chỉ quét riêng `edge_cache`; chạy `cleanup scan --only khong_ton_tai` báo lỗi danh sách rule hợp lệ.

## 6. Test cache trình duyệt (v0.3 — ưu tiên Microsoft Edge)

> **Lưu ý về VM**: VM test (Windows 10) có sẵn **Microsoft Edge (`msedge.exe`)** và có thể không cài Chrome, nên ưu tiên chạy đầy đủ kịch bản với Edge trước; Chrome là phần tùy chọn.

### 6.1. Kịch bản chính với Microsoft Edge (`edge_cache`)
1. Mở **Microsoft Edge**, truy cập vài trang web (và đăng nhập một tài khoản thử nghiệm nếu có) để tạo lịch sử duyệt web, cookies và dữ liệu cache.
2. **Khi Edge ĐANG MỞ** — xác nhận tiến trình đang chạy:
   ```powershell
   tasklist /FI "IMAGENAME eq msedge.exe"
   ```
   - [ ] Chạy `cleanup scan --only edge_cache`:
     - [ ] Vẫn hiển thị số file và dung lượng cache của Edge.
     - [ ] Có ghi chú `đang chạy (msedge.exe) — clean sẽ bỏ qua`.
   - [ ] Chạy `cleanup clean --only edge_cache` (dry-run):
     - [ ] Báo `[BỎ QUA]` cho `edge_cache` với lý do đang chạy `msedge.exe`, `TỔNG SẼ XÓA: 0 file, 0 B`.
   - [ ] Chạy `cleanup clean --only edge_cache --yes`:
     - [ ] Bỏ qua hoàn toàn `edge_cache`, không xóa file nào, file log ghi `[RULE:edge_cache] skipped=...`.
3. **Đóng hoàn toàn Microsoft Edge**:
   - Đóng mọi cửa sổ Edge (nếu Edge bật Startup Boost / chạy nền dưới khay hệ thống, thoát hẳn Edge trong System Tray hoặc tắt *Continue running background extensions and apps when Microsoft Edge is closed*).
   - Xác nhận không còn tiến trình `msedge.exe`:
     ```powershell
     tasklist /FI "IMAGENAME eq msedge.exe"
     ```
4. Chạy dọn cache Edge thật trong VM:
   ```powershell
   cleanup clean --only edge_cache --yes
   ```
   - [ ] `edge_cache` được xử lý bình thường, xóa các file cache vào Recycle Bin và ghi đầy đủ vào file log.
   - [ ] Chỉ đụng vào `Cache\Cache_Data`, `Code Cache`, `GPUCache` — **không** đụng tới `Cookies`, `History`, `Login Data`, `Local Storage`, `IndexedDB`.
5. Mở lại **Microsoft Edge** và kiểm tra:
   - [ ] Trình duyệt mở lên bình thường, không lỗi hồ sơ (profile).
   - [ ] Vẫn còn **Lịch sử (History)**, **Bookmarks**, **Local Storage** và trạng thái **đăng nhập (Cookies)**.

### 6.2. Kịch bản tùy chọn với Google Chrome (`chrome_cache`)
Nếu VM có cài Google Chrome, lặp lại đúng quy trình mục 6.1 với `chrome.exe` và `--only chrome_cache`:
- [ ] Khi Chrome đang mở: `scan --only chrome_cache` hiển thị dung lượng kèm ghi chú đang chạy; `clean --only chrome_cache --yes` bỏ qua hoàn toàn.
- [ ] Khi đã đóng hoàn toàn Chrome (`tasklist /FI "IMAGENAME eq chrome.exe"` không còn tiến trình): `clean --only chrome_cache --yes` dọn cache thành công.
- [ ] Mở lại Chrome: mở bình thường, vẫn còn đăng nhập và lịch sử duyệt web.
