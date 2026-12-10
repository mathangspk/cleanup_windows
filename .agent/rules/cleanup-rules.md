# Rules cho agent — cleanup_windows

## Bối cảnh
- Dự án: CLI dọn dẹp Windows viết bằng Rust (một crate duy nhất, toolchain MSVC).
- Kế hoạch chi tiết: xem `PLAN.md`. Chỉ làm đúng phiên bản đang thực hiện, không làm trước tính năng của phiên bản sau.
- Chủ dự án mới học Rust: giải thích mọi thay đổi bằng tiếng Việt, ngắn gọn, nêu rõ khái niệm Rust liên quan (ownership, borrow, Result, trait...) ngay trên đoạn code vừa viết.

## An toàn — BẮT BUỘC
- Mọi thao tác xóa file/thư mục CHỈ được nằm trong `src/delete.rs`. Không file nào khác được gọi `remove_file`, `remove_dir`, `remove_dir_all`, `trash::delete` hay tương đương.
- Mặc định là dry-run. Chế độ hàng loạt cần `--yes` để xóa thật. Với `clean --interactive`, người dùng chọn từng file, xem đường dẫn và gõ `yes` trên desktop Windows để chuyển các file đó vào Thùng rác.
- Mặc định xóa vào Recycle Bin (crate `trash`). Xóa vĩnh viễn chỉ khi có cờ riêng `--permanent`.
- Không đi theo symlink / junction / reparse point. Kiểm tra bằng `symlink_metadata`, không dùng `metadata`.
- Chỉ xóa bên trong các thư mục thuộc allowlist. Đường dẫn phải được chuẩn hóa (canonicalize) và kiểm tra nằm trong allowlist ngay trước khi xóa.
- Bỏ qua (không báo lỗi dừng chương trình) file đang bị khóa hoặc không đủ quyền; ghi lại vào log.
- KHÔNG BAO GIỜ tự chạy chương trình ở chế độ xóa thật trên máy này, kể cả xác nhận trong menu. Được phép chạy `cargo build`, `cargo test`, `cargo clippy`, `cargo fmt`, `cargo run -- scan` và `cargo run -- clean` (dry-run).
- Không chạy các lệnh xóa của shell: `rm`, `del`, `rmdir`, `rd`, `Remove-Item`, `format`, `diskpart`.
- Không bao giờ: dọn registry, tự xóa trong `C:\Windows\WinSxS`, xóa Prefetch.

## Chất lượng code
- Mọi tính năng mới phải có test dùng crate `tempfile`; code xóa phải có test cho trường hợp junction/symlink (không được xóa xuyên qua).
- Code phải qua `cargo fmt --check` và `cargo clippy -- -D warnings` trước khi báo hoàn thành.
- Không dùng `unsafe` khi chưa giải thích lý do và chưa được chủ dự án đồng ý.
- Không thêm crate mới ngoài danh sách trong `PLAN.md` khi chưa hỏi.
- Xử lý lỗi bằng `anyhow::Result`; không dùng `unwrap()`/`expect()` ngoài test.

## Git
- Không tự commit hoặc push.
- Commit message theo Conventional Commits (`feat:`, `fix:`, `chore:`, `refactor:`, `test:`, `docs:`).
