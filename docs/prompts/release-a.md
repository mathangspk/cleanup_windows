# v1.0 — Giai đoạn A: Release pipeline (chưa ký số)

## Tự làm trước
- v0.4 đã commit, CI xanh, đã test trong VM.
- Dùng **Planning mode**.

Quyết định đã chốt:
- **Release luôn tạo ở dạng draft.** Bạn xem lại rồi mới bấm Publish.
- **Liên kết tĩnh CRT**: máy người dùng không cần VC++ Redistributable.
- **Giữ `panic = "unwind"`**: nếu `abort` thì `Drop` của `ServiceGuard` không chạy khi panic, service không được khởi động lại.
- **SHA256 + build provenance attestation** để người dùng xác minh file tải về. Không giúp qua SmartScreen — chỉ chữ ký số làm được việc đó (xem `signing-b.md`).

## Prompt

````
Đọc PLAN.md và .agent/rules/cleanup-rules.md trước. Nhiệm vụ: chuẩn bị phát hành bản đầu tiên (v0.4.0) qua GitHub Releases. Phiên bản này CHƯA ký số, nhưng workflow phải có sẵn chỗ để thêm bước ký sau này.

## Trước khi viết code
Tạo implementation plan để tôi duyệt, gồm: các thay đổi trong Cargo.toml / .cargo/config.toml, nội dung file manifest, từng bước của release workflow theo đúng thứ tự, và danh sách file sẽ có trong bản release. Chỉ làm khi tôi đồng ý.

## Ngoại lệ được phép
Thêm build-dependency `winresource` để nhúng icon (nếu có), VERSIONINFO và application manifest vào file exe. Không thêm crate nào khác.

## 1. Cấu hình build
- Cargo.toml:
  - version = "0.4.0";
  - điền repository, readme, license = "MIT", keywords, categories;
  - [profile.release]: lto = true, codegen-units = 1, strip = true, opt-level = 3;
  - KHÔNG đặt panic = "abort", và thêm comment giải thích lý do (Drop của ServiceGuard ở v0.4 cần unwind).
- .cargo/config.toml: target x86_64-pc-windows-msvc dùng rustflags `-C target-feature=+crt-static`.
- build.rs dùng winresource:
  - VERSIONINFO: ProductName "cleanup", FileDescription, CompanyName "mathangspk", FileVersion/ProductVersion lấy từ CARGO_PKG_VERSION, LegalCopyright.
  - Manifest: requestedExecutionLevel = asInvoker (không tự bật UAC, đúng với v0.4), longPathAware = true, supportedOS cho Windows 10/11, UTF-8 activeCodePage.
- `cleanup --version` in ra version và commit hash ngắn. Lấy commit hash trong build.rs qua biến môi trường GITHUB_SHA khi chạy CI, chạy local thì ghi "dev". Không gọi git trong build.rs.

## 2. Tài liệu
- LICENSE: MIT, năm 2026, chủ sở hữu "mathangspk".
- README.md cho người dùng, bằng tiếng Việt, có thêm một đoạn tóm tắt ngắn bằng tiếng Anh ở đầu, gồm:
  - tool làm gì và KHÔNG làm gì (không dọn registry, không đụng WinSxS, không xóa Cookies/History);
  - cài đặt: tải zip, xác minh, giải nén;
  - cách dùng: scan, clean (dry-run và --yes), rules, dism, quyền admin;
  - các cơ chế an toàn (dry-run mặc định, Recycle Bin, thư mục cấm, junction);
  - xác minh file tải về:
    - `Get-FileHash .\cleanup-....zip -Algorithm SHA256` rồi so với SHA256SUMS.txt;
    - `gh attestation verify .\cleanup.exe --repo mathangspk/cleanup_windows`;
  - cảnh báo: bản chưa ký có thể bị SmartScreen chặn, cách bấm "More info → Run anyway", và cảnh báo chỉ nên làm vậy với file đã xác minh hash;
  - trỏ tới docs/rules.md.
- CHANGELOG.md theo chuẩn Keep a Changelog: viết mục cho 0.1.0 → 0.4.0 dựa trên PLAN.md và git log.

## 3. CI hiện tại (.github/workflows/ci.yml)
- Thêm bước `cargo build --release --locked` để bắt lỗi cấu hình release trước khi tag.
- Thêm `cargo test -- --ignored` dưới dạng job cho phép fail (continue-on-error), hoặc giải thích vì sao không nên chạy các test ignored trong CI.

## 4. Release workflow (.github/workflows/release.yml)
- Chạy khi push tag dạng `v*.*.*`. Runner windows-latest.
- permissions tối thiểu: contents: write, id-token: write, attestations: write.
- Pin MỌI action theo commit SHA đầy đủ, kèm comment ghi version (ví dụ `# v4.2.2`). Đây là workflow phát hành nên phải chống tấn công chuỗi cung ứng (supply chain).
- Các bước theo đúng thứ tự:
  1. checkout.
  2. Kiểm tra version trong tag khớp với version trong Cargo.toml; lệch thì fail.
  3. Kiểm tra CHANGELOG.md có mục cho version này; không có thì fail.
  4. cargo fmt --check, clippy -D warnings, cargo test --locked.
  5. cargo build --release --locked --target x86_64-pc-windows-msvc.
  6. [Chỗ dành cho bước ký số] Tạo một step tên "Sign executable", chỉ chạy khi biến `SIGNING_ENABLED == 'true'` (đặt ở repository variables). Hiện tại step chỉ in "Signing skipped". Comment ghi rõ: việc ký phải diễn ra TRƯỚC bước nén zip, tính hash và tạo attestation.
  7. Kiểm tra file exe: chạy `cleanup.exe --version`, phải ra đúng version; chạy `cleanup.exe rules --check` trên bộ default.
  8. Đóng gói `cleanup-v<ver>-x86_64-pc-windows-msvc.zip` gồm: cleanup.exe, README.md, LICENSE, CHANGELOG.md, docs/rules.md.
  9. Tạo SHA256SUMS.txt cho file zip và cho cleanup.exe.
  10. actions/attest-build-provenance cho cleanup.exe và file zip.
  11. Tạo GitHub Release ở dạng DRAFT (draft: true). Nội dung release lấy từ mục tương ứng trong CHANGELOG.md. Đính kèm zip và SHA256SUMS.txt.
- Không có step nào được tự publish release hay xóa tag.

## Giới hạn với agent
- KHÔNG tạo tag, KHÔNG push, KHÔNG chạy `gh release`.
- Được chạy local: `cargo build --release --locked`, `target\x86_64-pc-windows-msvc\release\cleanup.exe --version`, `... scan`, `... rules`.

## Hoàn thành khi
- fmt, clippy và test đều pass. Build release thành công.
- Kiểm tra file exe (dán output cho tôi):
  - `dumpbin /dependents` (nếu có Build Tools) hoặc cách tương đương, để xác nhận exe KHÔNG phụ thuộc vcruntime140.dll;
  - Properties → Details của exe hiện đúng version và ProductName (mô tả cách tôi tự kiểm tra);
  - kích thước file exe.
- Viết docs/release.md, checklist phát hành cho tôi:
  - bump version, cập nhật CHANGELOG, commit;
  - tạo tag `git tag v0.4.0` rồi `git push origin v0.4.0`;
  - chờ workflow, tải bản draft về VM, xác minh hash và attestation, chạy scan;
  - mới bấm Publish;
  - nếu Defender báo nhầm: gửi file tới Microsoft tại https://www.microsoft.com/en-us/wdsi/filesubmission.
- PLAN.md: thêm mục "v1.0 — Release" kèm checklist và tick các mục đã xong.
- Không commit. Liệt kê file đã sửa và đề xuất commit message.

## Giải thích cho tôi (tiếng Việt)
- build.rs chạy khi nào, và khác gì so với code trong src/.
- crt-static là gì, vì sao giúp người dùng không phải cài VC++ Redistributable.
- profile release: lto, codegen-units, strip ảnh hưởng gì tới kích thước và tốc độ.
- panic = unwind và abort khác nhau thế nào, liên hệ với ServiceGuard.
- vì sao pin action theo SHA thay vì @v4.
- attestation chứng minh được điều gì và KHÔNG chứng minh được điều gì.
````

## Trước khi bấm Publish bản đầu tiên
1. Đọc kỹ `release.yml`, đặc biệt phần `permissions` và các bước chạy khi có tag.
2. Tải bản draft về VM, xác minh hash, chạy `cleanup.exe scan`.
3. Tag đã push thì đừng xóa rồi dùng lại tên đó. Bản phát hành lỗi thì ra bản vá với version mới (`v0.4.1`).
