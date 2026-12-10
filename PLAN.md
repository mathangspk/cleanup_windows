# PLAN — cleanup_windows

CLI dọn dẹp Windows viết bằng Rust. Phát triển bằng Antigravity. Rules cho agent: `.agent/rules/cleanup-rules.md`.

## Nguyên tắc
1. **Đọc trước, xóa sau**: phần quét/báo cáo phải chạy ổn rồi mới làm phần xóa.
2. **Phần nguy hiểm nhỏ và tập trung**: mọi thao tác xóa chỉ nằm trong `src/delete.rs` (~100 dòng). Đây là file chủ dự án bắt buộc đọc từng dòng.
3. **An toàn mặc định**: dry-run mặc định. `--yes` xác nhận dọn hàng loạt. `--interactive` yêu cầu chọn và xác nhận từng lượt. Mặc định chuyển vào Thùng rác, chỉ dọn trong allowlist và bỏ qua symlink/junction.
4. **Test xóa thật chỉ trong Windows Sandbox / VM**, không chạy trên máy dev.

## Cấu trúc dự kiến
```
cleanup_windows/
├─ Cargo.toml
├─ PLAN.md
├─ .agent/rules/cleanup-rules.md
├─ .github/workflows/ci.yml
└─ src/
   ├─ main.rs      # entry, gọi cli
   ├─ cli.rs       # định nghĩa lệnh (clap derive)
   ├─ targets.rs   # danh sách mục dọn (v0.3: đọc từ TOML)
   ├─ scan.rs      # duyệt thư mục, tính dung lượng — chỉ đọc
   ├─ report.rs    # định dạng và in báo cáo kết quả quét
   └─ delete.rs    # NƠI DUY NHẤT được xóa file
```

## Crates được phép
`clap` (derive), `walkdir`, `anyhow`, `serde` + `toml`, `trash`, `bytesize`, `tempfile` (dev-dependency), `proptest` (dev-dependency). Thêm crate khác phải hỏi trước.

## Lộ trình

### v0 — Setup
- [ ] Cài `rustup` (toolchain `stable-x86_64-pc-windows-msvc`) + Visual Studio Build Tools (workload C++).
- [ ] Antigravity: cài extension `rust-analyzer`, `CodeLLDB`; đặt terminal execution ở chế độ cần duyệt (tắt auto/Turbo).
- [ ] Bật Windows Sandbox (Windows Features) — cần Windows Pro/Enterprise; máy Home thì dùng VM (Hyper-V không có trên Home → VirtualBox/VMware).
- [x] `cargo init`, `git init`, push lên `github.com/mathangspk/cleanup_windows`.
- [x] CI GitHub Actions (`windows-latest`): `cargo fmt --check`, `cargo clippy -- -D warnings`, `cargo test`.

### v0.1 — `scan` (chỉ đọc, không có code xóa)
- [x] `cleanup scan`: liệt kê từng mục + số file + tổng dung lượng, dòng tổng cuối.
- [x] Mục ban đầu: `%TEMP%`, `%LOCALAPPDATA%\CrashDumps`, thumbnail cache (`%LOCALAPPDATA%\Microsoft\Windows\Explorer\thumbcache_*.db`).
- [x] Bỏ qua thư mục không đọc được, không crash.
- [x] Không đi theo symlink/junction khi quét.
- [x] Test với `tempfile` và `proptest`.
- **Mục tiêu học Rust**: struct, enum, `Result`/`?`, iterator, module.

### v0.2 — `clean` (bắt đầu xóa — rủi ro cao)
- [x] `cleanup clean`: mặc định dry-run, in ra những gì SẼ xóa.
- [x] `cleanup clean --yes`: xóa vào Recycle Bin; `--permanent` để xóa vĩnh viễn.
- [x] Tùy chọn `--older-than <ngày>` (mặc định 1 ngày cho `%TEMP%`, tránh xóa file app đang dùng).
- [x] Kiểm tra allowlist + canonicalize ngay trước khi xóa; bỏ qua reparse point.
- [x] File bị khóa / không đủ quyền: bỏ qua, ghi log, báo tổng kết cuối.
- [x] Test: junction trỏ ra ngoài allowlist KHÔNG bị xóa xuyên qua; file ngoài allowlist không bị xóa.
- [x] Liên kết tĩnh CRT (`.cargo/config.toml` với `-C target-feature=+crt-static`) để `cleanup.exe` chạy trên máy Windows sạch không có VC++ Redistributable.
- [ ] Chủ dự án đọc toàn bộ `src/delete.rs` trước khi merge.
- [ ] Test xóa thật trong Sandbox/VM.
- **Mục tiêu học Rust**: ownership/borrow với `Path`/`PathBuf`, xử lý lỗi, viết test.

### v0.3 — Rules TOML
- [x] Đưa danh sách mục dọn ra file `rules.toml` (đường dẫn, pattern, tuổi file tối thiểu, cần admin hay không).
- [x] Thêm cache trình duyệt Chrome/Edge — chỉ dọn khi trình duyệt đã đóng.
- [x] `cleanup scan --only <tên>` / `clean --only <tên>`.
- [x] [`cleanup clean --interactive`](docs/interactive.md) chọn file từ các rule mặc định, chuyển vào Thùng rác và cập nhật dung lượng ổ hệ thống.
- [x] [`cleanup disk-usage`](docs/disk-usage.md) xem dung lượng đã cấp phát theo thư mục trên ổ hệ thống.
- **Mục tiêu học Rust**: `serde`, trait derive, validate config.

### v0.4 — Tính năng cần admin
- [ ] Phát hiện quyền admin; mục cần admin bị bỏ qua (kèm thông báo) khi không đủ quyền.
- [ ] `C:\Windows\Temp`.
- [ ] Windows Update cache (`C:\Windows\SoftwareDistribution\Download`): dừng service `wuauserv` trước, khởi động lại sau.
- [ ] Wrapper gọi `DISM /Online /Cleanup-Image /StartComponentCleanup` (không bao giờ tự xóa trong WinSxS).
- [ ] Thống kê dung lượng Recycle Bin — cần Win32 API `SHQueryRecycleBinW` (`unsafe`).

### Sau này (chưa làm)
- GUI (cân nhắc Tauri với frontend TypeScript).
- Code signing cho file exe (tránh Defender/SmartScreen gắn cờ).
- Tách workspace `core` / `cli` khi cần.

## Không bao giờ làm
- Dọn registry.
- Tự xóa trong `C:\Windows\WinSxS`.
- Xóa Prefetch.

## Học Rust song song
- The Rust Book chương 1–9: https://doc.rust-lang.org/book/
- Rustlings: https://github.com/rust-lang/rustlings
- Mỗi thay đổi: yêu cầu agent giải thích khái niệm Rust ngay trên đoạn code đó.
