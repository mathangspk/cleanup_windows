# Phân tích dung lượng theo thư mục

Mở Command Prompt hoặc PowerShell tại thư mục chứa bản mới của `cleanup.exe`.

```powershell
.\cleanup.exe disk-usage
.\cleanup.exe disk-usage --path "C:\Users" --top 20
.\cleanup.exe disk-usage --path "C:\local\vm"
```

Bảng xếp các thư mục và file cấp đầu theo dung lượng trên ổ. Thêm `--path` để đi sâu vào một thư mục. Khi phân tích từ gốc ổ, báo cáo tóm tắt nhóm Windows và hệ thống, các nhóm ngoài Windows và dung lượng chưa phân loại.

Lệnh chỉ đọc metadata trên ổ hệ thống NTFS. Các hard link có cùng ID chỉ được tính một lần trong một lượt quét. Với OneDrive, lệnh đo dung lượng đã cấp phát tại các vị trí có thể đọc cục bộ. Junction, symlink, thư mục cần tải từ cloud và thư mục bị chặn quyền được bỏ qua. Phần chưa phân loại có thể gồm các mục bị bỏ qua, metadata của NTFS và thay đổi dung lượng trong lúc quét.

Rust đọc các dòng kết quả thành `UsageEntry`, dùng iterator để cộng dung lượng và dùng `Result` để truyền lỗi. Bộ đọc được đóng gói trong file `.exe` lúc build bằng trình biên dịch .NET Framework 4.x trên Windows. [Metadata dung lượng và ID file của Windows](https://learn.microsoft.com/en-us/windows/win32/api/winbase/ns-winbase-file_id_extd_dir_info)
