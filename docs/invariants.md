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
| I5 | Chỉ `src/delete.rs` gọi API xóa; toàn bộ `src/` không có `remove_dir_all` | v0.2 | structural (grep `remove_file`/`remove_dir`/`trash::`/`remove_dir_all` trong `src/`) |
| I6 | DryRun ⇒ filesystem không đổi | v0.2 | `delete::tests::dry_run_deletes_nothing`, `delete::tests::prop_dry_run_does_not_modify_filesystem` |
| I7 | Mọi path bị xóa `p`: `canonical(p)` nằm **thực sự** bên trong `canonical(root)` (so theo component, không so chuỗi) | v0.2 | `delete::tests::prop_is_strictly_within_matches_reference`, `delete::tests::junction_inside_root_preserves_external_files`, `delete::tests::manual_candidate_outside_root_is_skipped`, `delete::tests::subdir_replaced_with_junction_after_plan_preserves_external_files` (+ Kani); xem CE1, CE5, CE6 |
| I8 | Không bao giờ xóa `root`; thư mục chỉ bị xóa khi rỗng và mtime trước khi xóa đủ cũ | v0.2 | `delete::tests::empty_dirs_removed_non_empty_and_root_preserved`, `delete::tests::fresh_empty_dir_is_preserved_when_older_than_is_set` |
| I9 | Root là, nằm trong (với cây cấm), hoặc là tổ tiên của thư mục cấm ⇒ từ chối (không xóa gì) | v0.2 | `delete::tests::forbidden_root_is_rejected`, `delete::tests::forbidden_ancestors_are_rejected_ce11`, `delete::tests::short_8_3_name_in_forbidden_list_rejects_long_root`, `delete::tests::onedrive_tree_is_forbidden_ce10`, `delete::tests::prop_is_forbidden_rejects_ancestors_and_tree_descendants` (+ Kani) |
| I10 | `--permanent` ⇒ `--yes` | v0.2 | `cli::tests::cli_permanent_without_yes_is_error` |
| I11 | Config hợp lệ ⇒ không rule nào trỏ vào / là cha của thư mục cấm; wildcard chỉ là `*` nguyên thành phần | v0.3 | `config::tests::prop_i11_valid_config_has_no_forbidden_path_or_bad_wildcard`, `config::tests::forbidden_paths_userprofile_and_drive_root_are_rejected`, `config::tests::nonexistent_path_under_forbidden_tree_and_valid_nonexistent_path`, `config::tests::invalid_wildcards_pro_star_and_double_star_are_rejected` |
| I12 | Tập service đang chạy sau `clean` = tập trước `clean` (khi chương trình kết thúc bình thường hoặc panic) | v0.4 | proptest trên state machine với ServiceControl giả |
| I13 | Tham số DISM ∈ {AnalyzeComponentStore, StartComponentCleanup}; không bao giờ `/ResetBase` | v0.4 | unit test + Kani |
| I14 | `unsafe` chỉ có trong `src/win32.rs` | v0.4 | structural (`#![deny(unsafe_code)]`) |
| I15 | `large-files` tuyệt đối chỉ đọc, chỉ quét trên ổ hệ thống (`%SystemDrive%`), không gọi `src/delete.rs`, không đi qua reparse/offline/recall/OneDrive/`$Recycle.Bin`/`System Volume Information` (kiểm tra trước khi gọi `read_dir`), và không cộng hard link thành tổng byte chắc chắn thu hồi | v0.3+ | `large_files::tests::*`, `report::tests::large_files_report_shows_logical_size_limits_and_no_reclaimable_total`, `cli_large_files_*` + proptest |
| I16 | Menu tương tác chỉ dọn các file đã chọn từ bộ rule mặc định trên ổ hệ thống, sau khi hiển thị đường dẫn đầy đủ và nhận `yes` trên desktop có terminal. Lượt dọn kiểm tra lại tuổi, mtime, kích thước, reparse point, tiến trình và cấu hình Thùng rác. Thư mục cha được giữ lại. | v0.3+ | `interactive::tests::*`, `delete::tests::selected_recycle_*`, `cli_interactive_rejects_redirected_input_and_conflicting_options` và [checklist VM](vm-test.md) |
| I17 | `disk-usage` chỉ đọc metadata trên ổ hệ thống NTFS, bỏ qua liên kết và thư mục cần tải từ cloud, tính dung lượng theo ID file để tránh cộng trùng hard link. | v0.3+ | `cli_disk_usage_*` |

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
Root `C:\Temp`, file `C:\Temp2\x`: `str::starts_with` trả `true`. → Bắt buộc dùng `Path::starts_with` (so theo component). Test: `delete::tests::prop_is_strictly_within_matches_reference`.

### CE5 — so canonical với không canonical (vi phạm I7/I9)
`std::fs::canonicalize` trên Windows trả đường dẫn dạng `\\?\C:\...`. So nó với root chưa canonicalize thì luôn lệch: hoặc từ chối mọi thứ, hoặc (với so sánh lỏng) chấp nhận sai. → Canonicalize **cả hai vế**. Test: `delete::tests::prop_is_strictly_within_matches_reference`, `delete::tests::manual_candidate_outside_root_is_skipped`, `delete::tests::subdir_replaced_with_junction_after_plan_preserves_external_files`.

### CE6 — tên ngắn 8.3 làm vô hiệu danh sách thư mục cấm (vi phạm I9) — **có thật trên máy này**
Trên máy dev, `%TEMP%` = `C:\Users\TECHNI~1\AppData\Local\Temp` (tên ngắn 8.3). Nếu danh sách cấm lưu chuỗi lấy thẳng từ biến môi trường và so với đường dẫn đã canonicalize (tên dài `C:\Users\technician\...`), hai bên không bao giờ bằng nhau → thư mục cấm lọt qua. → Canonicalize từng mục của danh sách cấm trước khi so; test với đường dẫn 8.3. Test: `delete::tests::short_8_3_name_in_forbidden_list_rejects_long_root`.

### CE7 — Drop không chạy (vi phạm I12)
Ctrl+C, process bị kill, hoặc `panic = "abort"` → `ServiceGuard::drop` không chạy → `wuauserv`/`bits` vẫn dừng. Chấp nhận (service tự khởi động khi cần), nhưng phải giữ `panic = "unwind"` và in sẵn lệnh khôi phục.

### CE8 — mtime bất thường (vi phạm "không panic")
File có mtime ở tương lai hoặc trước 1970 → `SystemTime::duration_since` trả `Err`. Không được `unwrap`; xử lý: coi là "mới" → giữ lại (an toàn). Test: `delete::tests::future_mtime_file_is_kept_without_panic`.

### CE9 — hard link làm sai số liệu (không vi phạm an toàn)
Xóa hard link trong %TEMP% chỉ xóa link, không giải phóng dung lượng nếu file còn link khác → báo cáo "đã giải phóng" bị thổi phồng. Chỉ ảnh hưởng báo cáo.

### CE10 — Known Folder Move của OneDrive (vi phạm I9)
Known Folder Move của OneDrive làm `%USERPROFILE%\Documents` (cũng như `Desktop`, `Pictures`) không phải thư mục dữ liệu thật mà nằm trong `%OneDrive%\...` → cấm cả cây `%OneDrive%`, `%OneDriveConsumer%`, `%OneDriveCommercial%`. Hướng triệt để sau này: `SHGetKnownFolderPath` (cần `unsafe`, để v0.4+). Test: `delete::tests::onedrive_tree_is_forbidden_ce10`.

### CE11 — thư mục cha của thư mục cấm lọt qua `is_forbidden` (vi phạm I9)
Nếu `is_forbidden` chỉ kiểm tra `root == f` (với mục exact) và `is_strictly_within(root, f)` (với cây cấm), thì một thư mục **tổ tiên** như `C:\Users`, `%USERPROFILE%\AppData`, hoặc thư mục cha của `%OneDrive%` sẽ không khớp và bị cho phép xóa toàn bộ bên trong (kể cả `%LOCALAPPDATA%`, `%APPDATA%`, hồ sơ user khác) khi v0.3 nạp rule từ TOML. → `is_forbidden` bắt buộc kiểm tra thêm `is_strictly_within(f, root)` với mọi mục trong cả `exact` lẫn `trees`. Test: `delete::tests::forbidden_ancestors_are_rejected_ce11`, `delete::tests::prop_is_forbidden_rejects_ancestors_and_tree_descendants`.

### CE12 — tổ tiên hoặc thành phần trên đường dẫn rule là symlink/junction (vi phạm I3/I7) — **xử lý ở v0.3**
Khi phân giải rule từ TOML (có hoặc không có wildcard `*`), nếu một **tổ tiên** trước `*` (ví dụ `...\User Data` bị tráo thành junction), chính thành phần khớp `*`, hoặc một thành phần **sau** `*` (ví dụ `...\Default\Cache` là junction) trỏ sang thư mục ngoài danh sách cấm, việc gọi thẳng `read_dir` hoặc `canonicalize` trên đường dẫn đích sẽ đi xuyên qua junction đó mà `delete::execute` không phát hiện được (vì đích sau canonicalize tự trở thành `canon_root`).
- **Giảm thiểu ở v0.3**: trong cả khâu validate (`validate_config_with`), khâu phân giải rule (`resolve_rules_with`) lẫn sát trước khi quét/xóa từng root thật trong `clean --yes` (`run_clean_real_with`), duyệt từ gốc xuống từng thành phần của đường dẫn **chưa canonicalize** bằng `fs::symlink_metadata` TRƯỚC khi duyệt thư mục wildcard hoặc gọi `canonicalize`. Không chuẩn hóa xuyên qua reparse point; bỏ qua root dính reparse kèm báo rõ root và lý do (kể cả qua `rules --check`). Mọi lỗi đọc metadata khác `NotFound` (như `PermissionDenied`) được xử lý fail-closed, tuyệt đối không chuyển thành đường dẫn an toàn; chỉ giữ hành vi dự kiến cho đường dẫn chưa tồn tại thật trên đĩa. Đồng thời vẫn giữ nguyên kiểm tra thư mục cấm hiện có (bao gồm tên ngắn 8.3).
- **Test hồi quy**: `config::tests::ce12_skips_root_when_ancestor_before_or_after_wildcard_or_direct_is_junction`, `config::tests::validate_does_not_canonicalize_through_reparse_and_keeps_forbidden_on_clean_ancestors`, `config::tests::validate_fails_closed_on_metadata_error_with_clear_diagnostics`, `config::tests::wildcard_expands_real_profiles_and_skips_junction_evil`, `config::tests::metadata_error_is_never_treated_as_safe_or_not_found`, `tests::clean_real_rechecks_ce12_before_scanning_and_deleting_root`, `cli_rules_check_and_dry_run_report_ce12_reparse_skipped_roots`.

## Quy ước
- Mỗi bug được sửa từ giờ trở đi phải kèm một test hồi quy; nếu bug thuộc hàm thuần thì viết thành property test.
- Phản ví dụ mới tìm ra → thêm vào file này kèm phiên bản sẽ xử lý.
