# Prompts cho Antigravity

Các prompt dùng để giao việc cho agent trong Antigravity, theo thứ tự lộ trình ở `PLAN.md`.
Mỗi file gồm: việc tự làm trước, prompt (copy nguyên khối), và checklist tự kiểm tra sau khi agent xong.

| File | Phiên bản | Ghi chú |
|---|---|---|
| [v0-setup.md](v0-setup.md) | v0 — Setup | cargo init, CI |
| [v0.1-scan.md](v0.1-scan.md) | v0.1 — scan | Chỉ đọc |
| [v0.2-clean.md](v0.2-clean.md) | v0.2 — clean | Rủi ro cao — lần đầu xóa file |
| [v0.3-rules-toml.md](v0.3-rules-toml.md) | v0.3 — Rules TOML | Cache trình duyệt |
| [v0.4-admin.md](v0.4-admin.md) | v0.4 — Admin | unsafe (chỉ win32.rs), service, DISM |
| [release-a.md](release-a.md) | v1.0 — Release | Chưa ký số, draft release |
| [signing-b.md](signing-b.md) | v1.0 — Code signing | Cần tài khoản/chứng chỉ trước |

Nguyên tắc chung:
- Bắt đầu phiên bản mới chỉ khi phiên bản trước đã commit và CI xanh.
- Dùng **Planning mode** (từ v0.1 trở đi) để duyệt implementation plan trước khi agent viết code.
- Terminal execution luôn ở chế độ cần duyệt; test xóa thật chỉ trong VM.
