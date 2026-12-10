# Dọn file bằng menu

Mở PowerShell trong Windows Terminal, vào thư mục chứa `cleanup.exe` rồi chạy:

```powershell
.\cleanup.exe clean --interactive
```

1. Xem bảng file đủ tuổi theo bộ rule mặc định. Nhập `n` hoặc `p` để đổi trang.
2. Nhập các số trên trang hiện tại, ví dụ `1,2`, rồi nhấn Enter.
3. Kiểm tra đường dẫn đầy đủ. Gõ `yes` rồi nhấn Enter để chuyển các file đã chọn vào Thùng rác. Nhấn Enter khi ô trống để hủy.
4. Xem số file đã chuyển, file bị bỏ qua, dung lượng ổ trống trước và sau, và danh sách được quét lại. Nhập `r` để quét lại hoặc `q` để thoát.

File trong Thùng rác vẫn chiếm dung lượng ổ đĩa. Bạn có thể khôi phục file trong Thùng rác từ Windows.

Nếu Command Prompt cũ hiện dấu hỏi thay cho chữ tiếng Việt, chọn font Consolas trong **Properties → Font**.

Dùng `--only temp` nếu muốn xem riêng file tạm hoặc `--page-size 10` để xem 10 file mỗi trang. Dùng [`large-files`](large-files.md) để kiểm kê file lớn.
