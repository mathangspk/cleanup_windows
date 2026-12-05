# Invariants — cleanup_windows

Danh sách bất biến (invariant) mà tool phải luôn giữ, cách kiểm chứng, và các phản ví dụ (counterexample) đã tìm ra bằng phân tích thiết kế (trước khi có code).

Cách kiểm chứng:
- **proptest**: property-based test, sinh input ngẫu nhiên.
- **Kani**: model checker cho Rust, chứng minh có giới hạn (bounded proof) trên hàm thuần. Kani không chạy native trên Windows → chạy trong WSL, chỉ cho hàm không đụng filesystem/Win32.
- **structural**: kiểm tra cấu trúc code (grep trong CI, `#![deny(unsafe_code)]`, ranh giới module).
- **không chứng minh được**: phụ thuộc hành vi OS/filesystem đồng thời; chỉ giảm thiểu.

## Bất biến

| # | Bất biến | Từ | Kiểm chứng |
|---|---|---|---|
| I1 | `Filter::matches(name)` ⇔ `len(name) ≥ len(prefix)+len(suffix)` ∧ name bắt đầu bằng prefix ∧ kết thúc bằng suffix (ASCII, không phân biệt hoa/thường); không bao giờ panic | v0.1 | proptest + Kani |
| I2 | `scan` không ghi/xóa/di chuyển file nào | v0.1 | structural (grep `remove_`/`write`/`rename` trong src/ ngoài delete.rs + log) |
| I3 | `scan` không đi qua reparse point (symlink, junction, mount point, cloud placeholder) | v0.1 | test tempdir + junction |
| I4 | Tổng của scan = tổng độc lập của các file thường khớp filter trong root | v0.1 | proptest trên cây thư mục sinh ngẫu nhiên |
| I5 | Chỉ `src/delete.rs` gọi API xóa; toàn bộ `src/` không có `remove_dir_all` | v0.2 | structural (CI grep) |
| I6 | DryRun ⇒ filesystem không đổi | v0.2 | proptest (snapshot cây trước/sau) |
| I7 | Mọi path bị xóa `p`: `canonical(p)` nằm **thực sự** bên trong `canonical(root)` (so theo component, không so chuỗi) | v0.2 | proptest cho hàm kiểm tra thuần + Kani; xem CE1, CE5, CE6 |
| I8 | Không bao giờ xóa `root`; thư mục chỉ bị xóa khi rỗng | v0.2 | test tempdir |
| I9 | Root thuộc danh sách thư mục cấm ⇒ không xóa gì | v0.2 | unit test + Kani trên hàm so sánh |
| I10 | `--permanent` ⇒ `--yes` | v0.2 | test CLI |
| I11 | Config hợp lệ ⇒ không rule nào trỏ vào / là cha của thư mục cấm; wildcard chỉ là `*` nguyên thành phần | v0.3 | proptest trên rule sinh ngẫu nhiên |
| I12 | Tập service đang chạy sau `clean` = tập trước `clean` (khi chương trình kết thúc bình thường hoặc panic) | v0.4 | proptest trên state machine với ServiceControl giả |
| I13 | Tham số DISM ∈ {AnalyzeComponentStore, StartComponentCleanup}; không bao giờ `/ResetBase` | v0.4 | unit test + Kani |
| I14 | `unsafe` chỉ có trong `src/win32.rs` | v0.4 | structural (`#![deny(unsafe_code)]`) |

## Phản ví dụ đã tìm ra

### CE1 — TOCTOU khi xóa theo đường dẫn (vi phạm I7) — **nghiêm trọng ở v0.4**
Kiểm tra `canonicalize(p)` nằm trong root rồi mới gọi `remove_file(p)` là hai bước tách rời. Giữa hai bước, một thư mục cha của `p` có thể bị thay bằng junction trỏ ra ngoài → `remove_file` xóa file bên ngoài root.
- **User-level (v0.2/v0.3, %TEMP%)**: kẻ tấn công phải là chính user đó → rủi ro thấp, chấp nhận được.
- **Admin (v0.4, `C:\Windows\Temp`)**: user thường có quyền tạo file/thư mục trong `C:\Windows\Temp`. User thường cài junction → tool chạy quyền admin xóa file tùy ý trên hệ thống. Đây là lỗi leo thang đặc quyền kinh điển của các tool dọn dẹp/antivirus.
- **Giảm thiểu cho v0.4** (chọn một):
  1. Bỏ rule `windows_temp` khỏi bộ mặc định cho tới khi có xóa theo handle.
  2. Xóa theo handle: mở bằng `FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS`, kiểm tra `GetFinalPathNameByHandleW` nằm trong root, rồi xóa qua chính handle đó (`SetFileInformationByHandle` + `FileDispositionInfoEx`). Cần thêm `unsafe` trong `win32.rs`.
  3. Với rule admin: bỏ qua mọi file/thư mục có owner không phải SYSTEM/Administrators/TrustedInstaller.
- `SoftwareDistribution\Download` chỉ admin ghi được → rủi ro thấp hơn nhiều.
- Chế độ Recycle Bin (crate `trash`, IFileOperation) cũng xóa theo đường dẫn → cùng lỗi.

### CE2 — prefix và suffix chồng lấn (vi phạm I1 nếu cài đặt ngây thơ)
`prefix = "ab"`, `suffix = "ba"`, `name = "aba"`: `starts_with && ends_with` trả `true`, đáp án đúng là `false`. Plan v0.1 đã có kiểm tra độ dài.

### CE3 — `to_lowercase()` làm lệch offset byte (vi phạm I1: panic)
`"İ"` (U+0130, 2 byte) khi lowercase thành `"i̇"` (3 byte). Cắt chuỗi theo độ dài prefix đã lowercase có thể rơi giữa ký tự UTF-8 → panic, hoặc khớp sai. → Dùng so sánh ASCII không phân biệt hoa/thường trên chuỗi gốc.

### CE4 — so sánh đường dẫn dạng chuỗi (vi phạm I7)
Root `C:\Temp`, file `C:\Temp2\x`: `str::starts_with` trả `true`. → Bắt buộc dùng `Path::starts_with` (so theo component).

### CE5 — so canonical với không canonical (vi phạm I7/I9)
`std::fs::canonicalize` trên Windows trả đường dẫn dạng `\\?\C:\...`. So nó với root chưa canonicalize thì luôn lệch: hoặc từ chối mọi thứ, hoặc (với so sánh lỏng) chấp nhận sai. → Canonicalize **cả hai vế**.

### CE6 — tên ngắn 8.3 làm vô hiệu danh sách thư mục cấm (vi phạm I9) — **có thật trên máy này**
Trên máy dev, `%TEMP%` = `C:\Users\TECHNI~1\AppData\Local\Temp` (tên ngắn 8.3). Nếu danh sách cấm lưu chuỗi lấy thẳng từ biến môi trường và so với đường dẫn đã canonicalize (tên dài `C:\Users\technician\...`), hai bên không bao giờ bằng nhau → thư mục cấm lọt qua. → Canonicalize từng mục của danh sách cấm trước khi so; test với đường dẫn 8.3.

### CE7 — Drop không chạy (vi phạm I12)
Ctrl+C, process bị kill, hoặc `panic = "abort"` → `ServiceGuard::drop` không chạy → `wuauserv`/`bits` vẫn dừng. Chấp nhận (service tự khởi động khi cần), nhưng phải giữ `panic = "unwind"` và in sẵn lệnh khôi phục.

### CE8 — mtime bất thường (vi phạm "không panic")
File có mtime ở tương lai hoặc trước 1970 → `SystemTime::duration_since` trả `Err`. Không được `unwrap`; xử lý: coi là "mới" → giữ lại (an toàn).

### CE9 — hard link làm sai số liệu (không vi phạm an toàn)
Xóa hard link trong %TEMP% chỉ xóa link, không giải phóng dung lượng nếu file còn link khác → báo cáo "đã giải phóng" bị thổi phồng. Chỉ ảnh hưởng báo cáo.

## Quy ước
- Mỗi bug được sửa từ giờ trở đi phải kèm một test hồi quy; nếu bug thuộc hàm thuần thì viết thành property test.
- Phản ví dụ mới tìm ra → thêm vào file này kèm phiên bản sẽ xử lý.
