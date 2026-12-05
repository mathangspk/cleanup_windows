# v1.0 — Giai đoạn B: Code signing

## Tự làm trước: chọn nơi cấp chữ ký

Thông tin dưới đây có thể đã thay đổi — kiểm tra lại trên trang chính thức trước khi đăng ký.

| Lựa chọn | Chi phí | Ký trong CI | Lưu ý |
|---|---|---|---|
| **SignPath Foundation** | Miễn phí cho dự án mã nguồn mở | Có (có GitHub Action) | Repo phải public, license OSI (MIT đạt), phải nộp đơn và được duyệt. **Đề xuất thử trước.** |
| **Azure Trusted Signing** (có thể đã đổi tên) | Khoảng 10 USD/tháng | Có (có GitHub Action) | Trước đây chỉ cấp cho một số nước (Mỹ, Canada, EU, UK). **Có thể chưa dùng được ở Việt Nam.** |
| **Certum Open Source Code Signing** | Khoảng vài chục EUR/năm | Khó (ký bằng SimplySign trên máy) | Cấp cho cá nhân nhiều nước. Ký thủ công rồi upload. |
| Chứng chỉ OV/EV thương mại (SSL.com eSigner, DigiCert KeyLocker…) | Vài trăm USD/năm | Có (HSM trên cloud) | Đắt. EV **không còn** giúp qua SmartScreen ngay lập tức. |

Dù đã ký, SmartScreen vẫn có thể cảnh báo thời gian đầu cho đến khi chứng chỉ có đủ reputation.

Có tài khoản/chứng chỉ rồi: repo → Settings → Secrets and variables → Actions, thêm các secret nhà cung cấp yêu cầu, và đặt variable `SIGNING_ENABLED = true`, `SIGNING_EXPECTED_SUBJECT = <tên trên chứng chỉ>`.

## Prompt

````
Đọc PLAN.md, .agent/rules/cleanup-rules.md, docs/release.md và .github/workflows/release.yml trước. Nhiệm vụ: thay step "Sign executable" (hiện chỉ in "Signing skipped") bằng bước ký số thật.

Nhà cung cấp tôi đã chọn: <SignPath Foundation | Azure Trusted Signing | khác: ...>
Các secret và variable tôi đã tạo trong repo: <liệt kê TÊN, không ghi giá trị>

## Trước khi viết code
Đọc tài liệu chính thức MỚI NHẤT của nhà cung cấp và GitHub Action tương ứng. Lập plan để tôi duyệt, gồm:
- các step sẽ thêm hoặc sửa;
- action nào, pin theo SHA nào;
- secret nào được dùng ở step nào;
- workflow cần thêm permission gì và vì sao.
Nếu nhà cung cấp yêu cầu luồng khác (ví dụ SignPath: upload artifact chưa ký → gửi yêu cầu ký → tải artifact đã ký về), vẽ lại thứ tự các step. Chỉ làm khi tôi đồng ý.

## Yêu cầu
- Chỉ ký cleanup.exe. Ký TRƯỚC khi nén zip, tính SHA256 và tạo attestation.
- Bắt buộc có timestamp (RFC 3161) từ timestamp server của nhà cung cấp, để chữ ký vẫn hợp lệ sau khi chứng chỉ hết hạn.
- Thuật toán digest: SHA256.
- Ký xong thì kiểm tra lại bằng `signtool verify /pa /v cleanup.exe` hoặc `Get-AuthenticodeSignature` (Status phải là Valid). Không hợp lệ thì workflow FAIL, không tạo release.
- Kiểm tra Subject của chứng chỉ khớp tên mong đợi (đặt trong repository variable SIGNING_EXPECTED_SUBJECT).
- Vẫn giữ điều kiện `SIGNING_ENABLED == 'true'`. Khi biến này bằng false thì workflow vẫn tạo được bản draft chưa ký như trước, kèm dòng cảnh báo "UNSIGNED BUILD" trong nội dung release.
- Bảo mật:
  - không echo secret ra log; không ghi chứng chỉ hay private key xuống đĩa nếu không bắt buộc; nếu bắt buộc thì xóa ở step cuối với `if: always()`;
  - step ký chỉ được chạy khi workflow kích hoạt bởi tag trên repo gốc, KHÔNG chạy cho pull_request hay repo fork;
  - nếu nhà cung cấp hỗ trợ OIDC (federated credential) thì dùng OIDC thay cho secret dài hạn.

## Giới hạn với agent
- KHÔNG tạo tag, push hay chạy workflow.
- Không đọc hay in giá trị secret.

## Hoàn thành khi
- actionlint (nếu cài được) hoặc kiểm tra cú pháp YAML pass.
- Cập nhật docs/release.md:
  - các bước xác minh chữ ký sau khi tải về: Properties → Digital Signatures, `Get-AuthenticodeSignature .\cleanup.exe`;
  - phải làm gì khi chứng chỉ sắp hết hạn;
  - phải làm gì nếu nghi secret bị lộ: thu hồi, xoay vòng (rotate), đánh dấu các release đã ký bằng secret đó.
- README.md: bỏ hoặc sửa lại đoạn cảnh báo về bản chưa ký, thêm hướng dẫn xác minh chữ ký.
- Không commit. Liệt kê file đã sửa và đề xuất commit message.

## Giải thích cho tôi (tiếng Việt)
- Authenticode là gì; chữ ký, chứng chỉ và timestamp khác nhau thế nào.
- Vì sao phải ký trước khi tính hash và tạo attestation.
- Vì sao đã ký mà SmartScreen vẫn có thể cảnh báo trong thời gian đầu.
- OIDC và secret dài hạn: rủi ro khác nhau thế nào.
````

## Tự kiểm tra sau
1. Đọc diff của `release.yml`: secret chỉ xuất hiện ở step ký, step ký không chạy cho pull_request/fork.
2. Tải bản draft về VM: tab Digital Signatures hiện đúng tên, có timestamp; `Get-AuthenticodeSignature` trả `Valid`.
