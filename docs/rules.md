# Hướng dẫn cấu hình `rules.toml` (v0.3)

`cleanup` đọc danh sách các mục dọn dẹp từ file cấu hình định dạng TOML thay vì viết cứng trong mã nguồn. Bạn có thể dùng bộ quy tắc mặc định hoặc tự tùy chỉnh thêm rule cho máy của mình.

## 1. Thứ tự ưu tiên nạp rules

Khi chạy `cleanup scan`, `cleanup clean` hoặc `cleanup rules`, chương trình nạp rules theo thứ tự ưu tiên sau (dừng ở nguồn đầu tiên tìm thấy) và luôn in ra dòng `Đang dùng rules: <nguồn>`:

1. File chỉ định qua tham số toàn cục `--rules <FILE>` (dùng được cho mọi lệnh).
2. File cấu hình cá nhân tại `%APPDATA%\cleanup\rules.toml` (nếu file tồn tại).
3. Bộ quy tắc mặc định nhúng sẵn trong file thực thi (`rules/default.toml`).

> Nếu file được chỉ định bằng `--rules` hoặc `%APPDATA%\cleanup\rules.toml` bị lỗi cú pháp hoặc không vượt qua kiểm tra an toàn, chương trình sẽ **báo lỗi và dừng ngay**, không tự rơi về bộ mặc định.

## 2. Xuất bộ mặc định và kiểm tra cấu hình

Xuất bộ mặc định (TOML thuần trên `stdout`) để tạo file tùy chỉnh.
> **Lưu ý cho Windows PowerShell 5.1**: toán tử chuyển hướng `>` trong PowerShell 5.1 tự mã hóa file thành **UTF-16 LE**, còn `cleanup` đọc file TOML dạng **UTF-8**. Vì vậy hãy chuyển hướng qua `cmd /c` để giữ nguyên UTF-8:

```powershell
New-Item -ItemType Directory -Force -Path "$env:APPDATA\cleanup" | Out-Null
cmd /c 'cleanup rules --dump-default > "%APPDATA%\cleanup\rules.toml"'
```

Kiểm tra (validate) file cấu hình trước khi sử dụng (mã thoát khác 0 nếu có lỗi, báo hết toàn bộ lỗi kèm `id` của từng rule, đồng thời liệt kê các root sẽ bị bỏ qua do symlink/junction nếu có):

```powershell
cleanup rules --check "$env:APPDATA\cleanup\rules.toml"
```

Xem danh sách rule, các đường dẫn sau khi mở rộng và trạng thái thực tế:

```powershell
cleanup rules
cleanup rules --rules .\my-rules.toml
```

## 3. Schema của `rules.toml`

```toml
version = 1

[[rule]]
id = "temp"                    # Bắt buộc, duy nhất, chỉ gồm [a-z0-9_]
name = "Temp"                  # Bắt buộc, tên hiển thị (không để trống)
path = '%TEMP%'                # Bắt buộc: 1 chuỗi hoặc mảng chuỗi đường dẫn tuyệt đối
recursive = true               # Tùy chọn, mặc định: true
min_age_days = 1               # Tùy chọn, mặc định: 0 (số ngày tối thiểu trước khi xóa)
file_prefix = ""               # Tùy chọn, lọc theo tiền tố tên file (không phân biệt hoa/thường ASCII)
file_suffix = ""               # Tùy chọn, lọc theo hậu tố tên file (không phân biệt hoa/thường ASCII)
skip_if_running = []           # Tùy chọn, mặc định: [] (vd ["msedge.exe"])
requires_admin = false         # Tùy chọn, mặc định: false
```

### Lưu ý về schema
- `version` bắt buộc bằng `1`; mọi giá trị khác đều bị từ chối.
- Chương trình bật kiểm tra chặt tên trường (`deny_unknown_fields`): gõ sai tên trường (ví dụ `min_age_day` thay vì `min_age_days`) sẽ báo lỗi ngay lúc parse.
- Khuyến nghị dùng nháy đơn `'...'` (literal string trong TOML) cho đường dẫn Windows để không phải viết lặp dấu `\\`.
- `path` chấp nhận **một chuỗi đơn** (`path = '%TEMP%'`) hoặc **mảng chuỗi** (`path = ['...', '...']`) khi một mục gồm nhiều thư mục cache liên quan (như `chrome_cache` và `edge_cache`).
- Các biến môi trường dạng `%VAR%` (ví dụ `%TEMP%`, `%LOCALAPPDATA%`) được tự động mở rộng. Nếu biến không tồn tại hoặc rỗng, rule đó sẽ bị bỏ qua kèm cảnh báo (không crash).

## 4. Ví dụ thêm một rule mới

Giả sử bạn muốn dọn thư mục cache của một ứng dụng lưu tại `%LOCALAPPDATA%\MyApp\Cache`, chỉ xóa các file `.tmp` cũ hơn 7 ngày và chỉ dọn khi `myapp.exe` đã đóng:

```toml
[[rule]]
id = "myapp_cache"
name = "MyApp Cache"
path = '%LOCALAPPDATA%\MyApp\Cache'
recursive = true
min_age_days = 7
file_suffix = ".tmp"
skip_if_running = ["myapp.exe"]
```

Sau khi thêm vào `%APPDATA%\cleanup\rules.toml`, kiểm tra và xem thử bằng dry-run:

```powershell
cleanup rules --check "$env:APPDATA\cleanup\rules.toml"
cleanup scan --only myapp_cache
cleanup clean --only myapp_cache
```

## 5. Các giới hạn an toàn

### Thư mục cấm (bị từ chối ngay khi validate)
Để tránh xóa nhầm hệ thống hoặc dữ liệu cá nhân, `cleanup` tái sử dụng trực tiếp danh sách cấm của `src/delete.rs` và từ chối mọi rule có đường dẫn:
- Là gốc ổ đĩa (`C:\`, `D:\`...).
- Trùng hoặc là **thư mục cha (tổ tiên)** của các thư mục cấm (`%USERPROFILE%`, `%APPDATA%`, `%LOCALAPPDATA%`, ví dụ `C:\Users` hay `%USERPROFILE%\AppData`).
- Nằm bên trong các cây cấm: `%SystemRoot%`, `%ProgramFiles%`, `%ProgramFiles(x86)%`, `%ProgramData%`, `%OneDrive%` / `%OneDriveConsumer%` / `%OneDriveCommercial%`, và các thư mục cá nhân (`Documents`, `Desktop`, `Downloads`, `Pictures`, `Videos`, `Music`).
- Các đường dẫn **chưa tồn tại trên đĩa** vẫn được kiểm tra bằng cách chuẩn hóa tổ tiên gần nhất còn tồn tại (xử lý cả tên ngắn 8.3 như `TECHNI~1`) rồi ghép phần còn lại trước khi đối chiếu danh sách cấm.
- Đường dẫn tương đối (vd `foo\bar`, `\Temp`) hoặc chứa thành phần `..` đều bị từ chối.

### Quy tắc wildcard `*`
- Ký tự `*` **chỉ hợp lệ khi đứng nguyên một thành phần đường dẫn** (ví dụ `...\User Data\*\Cache\Cache_Data`).
- Các dạng ghép hoặc đệ quy như `Pro*`, `*Cache`, `**` bị từ chối ngay khi validate.
- `*` chỉ mở rộng các **thư mục con trực tiếp** không phải symlink/junction.
- Tiền tố đứng trước `*` cũng phải vượt qua kiểm tra thư mục cấm (ví dụ `C:\*` hay `%USERPROFILE%\*` bị từ chối).

### Không đi qua symlink / junction (kể cả ở tổ tiên — CE12)
- Trước mọi thao tác chuẩn hóa đường dẫn (`canonicalize`), duyệt wildcard (`read_dir`) hay quét/xóa thật, chương trình duyệt từ gốc xuống từng thành phần của đường dẫn chưa canonicalize bằng `symlink_metadata`.
- Nếu phát hiện symlink/junction/reparse point ở **bất kỳ thành phần nào** (tổ tiên trước `*`, ngay tại `*`, hay thành phần sau `*`), chương trình không chuẩn hóa xuyên qua liên kết đó mà bỏ qua root kèm thông báo rõ đường dẫn và lý do (hiển thị ở `rules --check`, `rules`, `scan`, `clean` và file log).
- Trong `clean --yes`, kiểm tra CE12 còn được chạy lại sát trước khi quét và xóa từng root thật.
- Nếu đọc metadata gặp lỗi (như thiếu quyền truy cập, khác `NotFound`), chương trình xử lý fail-closed và không bao giờ coi đường dẫn đó là an toàn.

### Kiểm tra tiến trình đang chạy (`skip_if_running`)
- `cleanup` chạy lệnh chỉ đọc `tasklist /FO CSV /NH` và so sánh tên tiến trình không phân biệt hoa/thường.
- Khi tiến trình đang chạy: `scan` vẫn hiển thị dung lượng kèm ghi chú `đang chạy (...) — clean sẽ bỏ qua`; `clean` (kể cả dry-run) sẽ bỏ qua rule đó.
- Ở chế độ `clean --yes`, ngoài bước sàng lọc ban đầu, các target có `skip_if_running` còn được **kiểm tra lại ngay trước khi xóa** để phòng trường hợp người dùng mở trình duyệt trong lúc các mục khác (như `Temp`) đang dọn.
- **Fail-closed**: nếu không chạy được `tasklist`, `tasklist` thoát với mã lỗi khác 0, hoặc đầu ra không parse/xác thực được (lúc bắt đầu hoặc khi kiểm tra lại trước lúc xóa), `clean` (kể cả dry-run) sẽ bỏ qua toàn bộ rule/target có `skip_if_running` kèm lý do; các rule không đặt `skip_if_running` vẫn hoạt động bình thường.

### Không hỗ trợ `requires_admin = true` trong v0.3
- Các rule đặt `requires_admin = true` vẫn được kiểm tra hợp lệ khi validate, nhưng ở v0.3 sẽ tự động bị bỏ qua kèm thông báo `cần admin — hỗ trợ từ v0.4`.
