# v0 — Setup

## Tự làm trước (agent không tự cài phần mềm / đổi cài đặt hệ thống)
1. Cài Visual Studio Build Tools (workload "Desktop development with C++"), rồi cài `rustup` từ https://rustup.rs (chọn mặc định, toolchain MSVC).
2. Antigravity: cài extension `rust-analyzer`, `CodeLLDB`; đặt terminal execution ở chế độ cần duyệt.
3. VM để test xóa: chưa cần ngay, làm trước v0.2.

## Prompt

````
Đọc PLAN.md và .agent/rules/cleanup-rules.md trước. Nhiệm vụ: hoàn thành phần còn lại của "v0 — Setup" (repo git đã có, đã push lên GitHub; tôi đã tự cài rustup và Build Tools).

Làm lần lượt, dừng lại báo tôi nếu bước nào lỗi:

1. Kiểm tra môi trường: chạy `rustc -V`, `cargo -V`, `rustup show`. Xác nhận toolchain là stable-x86_64-pc-windows-msvc. Nếu thiếu clippy/rustfmt thì đề xuất lệnh `rustup component add clippy rustfmt` để tôi duyệt.

2. Khởi tạo project trong thư mục hiện tại (KHÔNG tạo thư mục con): `cargo init --name cleanup`.
   - Không được ghi đè hay xóa PLAN.md, .agent/ và docs/.
   - Cargo.toml: edition 2024, description ngắn, license MIT. Chưa thêm dependency nào ở bước này.
   - Thêm `rust-toolchain.toml` cố định channel stable, components clippy + rustfmt.
   - .gitignore phải có /target.
   - src/main.rs: chỉ in ra tên và version (lấy từ env!("CARGO_PKG_VERSION")). Chưa viết logic scan/clean.

3. Tạo CI tại .github/workflows/ci.yml:
   - Chạy khi push và pull_request vào main, runner windows-latest.
   - Các bước: checkout → cài Rust stable (dtolnay/rust-toolchain, components clippy, rustfmt) → cache (Swatinem/rust-cache) → `cargo fmt --check` → `cargo clippy --all-targets -- -D warnings` → `cargo test`.
   - Dùng version action cụ thể (ví dụ @v4), không dùng @master cho checkout.

4. Kiểm tra local: chạy `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, `cargo run`. Tất cả phải pass.

5. Cập nhật PLAN.md: đánh dấu [x] các mục v0 đã xong (cargo init, CI). Để nguyên các mục tôi tự làm (rustup, extension, Sandbox/VM) — tôi sẽ tự tick.

6. Không commit, không push. Khi xong:
   - Liệt kê các file đã tạo/sửa.
   - Đề xuất 1 commit message theo Conventional Commits.
   - Giải thích bằng tiếng Việt cho người mới học Rust: Cargo.toml, Cargo.lock, thư mục target/, rust-toolchain.toml, file CI làm gì, và từng dòng trong src/main.rs (macro println!, env!).
````

## Tự kiểm tra sau
- `PLAN.md`, `.agent/` và `docs/` vẫn còn nguyên.
- `git status` không có thư mục `target/`.
- Commit, push, rồi xem tab Actions trên GitHub: CI phải xanh.
