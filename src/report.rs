use std::collections::HashMap;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, LineWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use bytesize::ByteSize;

use crate::config::{ResolvedRule, RuleStatus, SkippedRoot};
use crate::delete::{DeleteEvent, DeleteMode, DeleteReport, SkipReason};
use crate::large_files::{LargeFileCategory, LargeFilesReport};
use crate::scan::Candidate;
use crate::targets::{Filter, Target};

const DRY_RUN_PREVIEW_LIMIT: usize = 20;
const MAX_LOG_COLLISION_RETRIES: u32 = 1000;

/// Trạng thái hiển thị của một dòng trong báo cáo `scan`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanEntryStatus {
    Ok,
    NotFound,
    Skipped(String),
}

/// Một dòng kết quả quét (đã gộp theo rule nếu rule mở rộng nhiều root).
#[derive(Debug)]
pub struct ScanReportEntry {
    pub id: String,
    pub name: String,
    pub path_display: String,
    pub files: u64,
    pub bytes: u64,
    pub status: ScanEntryStatus,
    pub note: Option<String>,
    pub errors: Vec<(PathBuf, String)>,
    pub skipped_roots: Vec<SkippedRoot>,
}

/// Một rule bị bỏ qua trước khi chạy `clean` (do requires_admin, thiếu env, process đang chạy, hoặc fail-closed).
#[derive(Debug, Clone)]
pub struct SkippedRuleNotice {
    pub id: String,
    pub name: String,
    pub reason: String,
}

/// Một mục tiêu cụ thể (1 root đã mở rộng) trong kế hoạch dry-run.
pub struct CleanPlanItem<'a> {
    pub target: &'a Target,
    pub exists: bool,
    pub older_than_days: u64,
    pub candidates: Vec<Candidate>,
}

/// Kết quả xử lý từng target trong lượt `--yes`.
pub enum TargetCleanOutcome {
    NotFound,
    Skipped(String),
    Done(DeleteReport),
    Error(String),
}

struct ReportRow<'a> {
    name: &'a str,
    path: &'a str,
    files: String,
    size: String,
    note: &'a str,
}

/// In báo cáo kết quả quét ra stdout dạng bảng.
pub fn print_scan_report(entries: &[ScanReportEntry], verbose: bool) -> Result<()> {
    let mut stdout = io::stdout().lock();
    write_scan_report(&mut stdout, entries, verbose)
}

/// Ghi báo cáo kết quả quét ra một đầu ra bất kỳ triển khai `std::io::Write`.
pub fn write_scan_report<W: Write>(
    writer: &mut W,
    entries: &[ScanReportEntry],
    verbose: bool,
) -> Result<()> {
    let has_notes = entries.iter().any(|e| e.note.is_some());

    let rows: Vec<ReportRow<'_>> = entries
        .iter()
        .map(|entry| {
            let (files, size) = match &entry.status {
                ScanEntryStatus::Ok => (
                    entry.files.to_string(),
                    ByteSize::b(entry.bytes).to_string(),
                ),
                ScanEntryStatus::NotFound => ("-".to_string(), "không tồn tại".to_string()),
                ScanEntryStatus::Skipped(reason) => ("-".to_string(), format!("bỏ qua: {reason}")),
            };

            ReportRow {
                name: &entry.name,
                path: &entry.path_display,
                files,
                size,
                note: entry.note.as_deref().unwrap_or(""),
            }
        })
        .collect();

    let total_files: u64 = entries
        .iter()
        .filter(|e| matches!(e.status, ScanEntryStatus::Ok))
        .map(|e| e.files)
        .sum();

    let total_bytes: u64 = entries
        .iter()
        .filter(|e| matches!(e.status, ScanEntryStatus::Ok))
        .map(|e| e.bytes)
        .sum();

    let total_files_str = total_files.to_string();
    let total_size_str = ByteSize::b(total_bytes).to_string();

    let header_name = "Tên";
    let header_path = "Đường dẫn";
    let header_files = "Số file";
    let header_size = "Dung lượng";
    let header_note = "Ghi chú";
    let total_label = "TỔNG";

    let name_w = rows
        .iter()
        .map(|r| r.name.chars().count())
        .chain([header_name.chars().count(), total_label.chars().count()])
        .max()
        .unwrap_or(0);

    let path_w = rows
        .iter()
        .map(|r| r.path.chars().count())
        .chain([header_path.chars().count()])
        .max()
        .unwrap_or(0);

    let files_w = rows
        .iter()
        .map(|r| r.files.chars().count())
        .chain([
            header_files.chars().count(),
            total_files_str.chars().count(),
        ])
        .max()
        .unwrap_or(0);

    let size_w = rows
        .iter()
        .map(|r| r.size.chars().count())
        .chain([header_size.chars().count(), total_size_str.chars().count()])
        .max()
        .unwrap_or(0);

    if has_notes {
        let note_w = rows
            .iter()
            .map(|r| r.note.chars().count())
            .chain([header_note.chars().count()])
            .max()
            .unwrap_or(0);

        writeln!(
            writer,
            "{:<name_w$} | {:<path_w$} | {:>files_w$} | {:>size_w$} | {:<note_w$}",
            header_name, header_path, header_files, header_size, header_note
        )?;

        let separator = format!(
            "{}-+-{}-+-{}-+-{}-+-{}",
            "-".repeat(name_w),
            "-".repeat(path_w),
            "-".repeat(files_w),
            "-".repeat(size_w),
            "-".repeat(note_w),
        );
        writeln!(writer, "{separator}")?;

        for row in &rows {
            writeln!(
                writer,
                "{:<name_w$} | {:<path_w$} | {:>files_w$} | {:>size_w$} | {:<note_w$}",
                row.name, row.path, row.files, row.size, row.note
            )?;
        }

        writeln!(writer, "{separator}")?;
        writeln!(
            writer,
            "{:<name_w$} | {:<path_w$} | {:>files_w$} | {:>size_w$} | {:<note_w$}",
            total_label, "", total_files_str, total_size_str, ""
        )?;
    } else {
        writeln!(
            writer,
            "{:<name_w$} | {:<path_w$} | {:>files_w$} | {:>size_w$}",
            header_name, header_path, header_files, header_size
        )?;

        let separator = format!(
            "{}-+-{}-+-{}-+-{}",
            "-".repeat(name_w),
            "-".repeat(path_w),
            "-".repeat(files_w),
            "-".repeat(size_w),
        );
        writeln!(writer, "{separator}")?;

        for row in &rows {
            writeln!(
                writer,
                "{:<name_w$} | {:<path_w$} | {:>files_w$} | {:>size_w$}",
                row.name, row.path, row.files, row.size
            )?;
        }

        writeln!(writer, "{separator}")?;
        writeln!(
            writer,
            "{:<name_w$} | {:<path_w$} | {:>files_w$} | {:>size_w$}",
            total_label, "", total_files_str, total_size_str
        )?;
    }

    let skipped_roots: Vec<(&str, &SkippedRoot)> = entries
        .iter()
        .flat_map(|e| e.skipped_roots.iter().map(move |sr| (e.id.as_str(), sr)))
        .collect();
    if !skipped_roots.is_empty() {
        writeln!(writer)?;
        writeln!(writer, "Root bị bỏ qua ({}):", skipped_roots.len())?;
        for (rule_id, sr) in skipped_roots {
            writeln!(writer, "  [{rule_id}] {}: {}", sr.path.display(), sr.reason)?;
        }
    }

    let total_errors: usize = entries.iter().map(|e| e.errors.len()).sum();
    if total_errors > 0 {
        writeln!(writer)?;
        if verbose {
            writeln!(writer, "{total_errors} mục không đọc được:")?;
            for entry in entries {
                for (path, err) in &entry.errors {
                    writeln!(writer, "  [{}] {}: {}", entry.id, path.display(), err)?;
                }
            }
        } else {
            writeln!(
                writer,
                "{total_errors} mục không đọc được (dùng --verbose để xem)"
            )?;
        }
    }

    Ok(())
}

/// In danh sách các rule sau khi phân giải cho lệnh `cleanup rules`.
pub fn print_rules_list(resolved_rules: &[ResolvedRule]) -> Result<()> {
    let mut stdout = io::stdout().lock();
    write_rules_list(&mut stdout, resolved_rules)
}

pub fn write_rules_list<W: Write>(writer: &mut W, resolved_rules: &[ResolvedRule]) -> Result<()> {
    for item in resolved_rules {
        let status_text = match &item.status {
            RuleStatus::Ok => "ok".to_string(),
            RuleStatus::Skipped(reason) => format!("bỏ qua ({reason})"),
            RuleStatus::ProcessRunning(procs) => {
                format!("bỏ qua khi clean (đang chạy: {})", procs.join(", "))
            }
            RuleStatus::ProcessCheckFailed(err) => {
                format!("bỏ qua khi clean (không kiểm tra được tiến trình: {err})")
            }
        };

        let filter_desc = match item.rule.filter() {
            Filter::All => "tất cả file".to_string(),
            Filter::FileNamePrefixSuffix { prefix, suffix } => {
                format!("prefix='{prefix}', suffix='{suffix}'")
            }
        };

        writeln!(writer)?;
        writeln!(writer, "[{}] {}", item.rule.id, item.rule.name)?;
        writeln!(writer, "  Trạng thái : {status_text}")?;
        writeln!(
            writer,
            "  Tùy chọn   : recursive={}, min_age_days={}, lọc={filter_desc}",
            item.rule.recursive, item.rule.min_age_days
        )?;
        if !item.rule.skip_if_running.is_empty() {
            writeln!(
                writer,
                "  Bỏ qua nếu : {} đang chạy",
                item.rule.skip_if_running.join(", ")
            )?;
        }

        if matches!(item.status, RuleStatus::Skipped(_)) {
            writeln!(writer, "  Đường dẫn  : (chưa mở rộng do rule bị bỏ qua)")?;
        } else if item.roots.is_empty() {
            writeln!(writer, "  Đường dẫn  : (không có thư mục tồn tại)")?;
        } else {
            writeln!(writer, "  Đường dẫn  :")?;
            for root in &item.roots {
                writeln!(writer, "    - {}", root.display())?;
            }
        }

        if !item.skipped_roots.is_empty() {
            writeln!(writer, "  Root bị bỏ qua:")?;
            for sr in &item.skipped_roots {
                writeln!(writer, "    - {}: {}", sr.path.display(), sr.reason)?;
            }
        }
    }

    Ok(())
}

fn skip_reason_label(reason: SkipReason) -> &'static str {
    match reason {
        SkipReason::LockedOrPermission => "locked/permission",
        SkipReason::ReparsePoint => "reparse",
        SkipReason::OutsideRoot => "ngoài root",
        SkipReason::ModifiedTooRecent => "file đã thay đổi",
        SkipReason::Other => "lỗi khác",
    }
}

/// Khóa ASCII cố định cho file log để dễ grep/parse.
fn skip_reason_log_key(reason: SkipReason) -> &'static str {
    match reason {
        SkipReason::LockedOrPermission => "locked",
        SkipReason::ReparsePoint => "reparse",
        SkipReason::OutsideRoot => "outside_root",
        SkipReason::ModifiedTooRecent => "modified",
        SkipReason::Other => "other",
    }
}

/// In kế hoạch dry-run cho từng mục: số file, dung lượng, tối đa 20 ví dụ (`--verbose` in hết).
pub fn print_dry_run_report(
    plans: &[CleanPlanItem<'_>],
    empty_wildcard_rules: &[(String, String)],
    skipped_rules: &[SkippedRuleNotice],
    skipped_roots: &[(String, SkippedRoot)],
    verbose: bool,
) -> Result<()> {
    let mut stdout = io::stdout().lock();
    write_dry_run_report(
        &mut stdout,
        plans,
        empty_wildcard_rules,
        skipped_rules,
        skipped_roots,
        verbose,
    )
}

pub fn write_dry_run_report<W: Write>(
    writer: &mut W,
    plans: &[CleanPlanItem<'_>],
    empty_wildcard_rules: &[(String, String)],
    skipped_rules: &[SkippedRuleNotice],
    skipped_roots: &[(String, SkippedRoot)],
    verbose: bool,
) -> Result<()> {
    let mut total_files: usize = 0;
    let mut total_bytes: u64 = 0;

    writeln!(writer, "[DRY-RUN] Chưa xóa file nào.\n")?;
    for plan in plans {
        if !plan.exists {
            writeln!(
                writer,
                "{} ({}) — {}: không tồn tại",
                plan.target.name,
                plan.target.id,
                plan.target.root.display()
            )?;
            continue;
        }

        let count = plan.candidates.len();
        let bytes: u64 = plan.candidates.iter().map(|c| c.size).sum();
        total_files += count;
        total_bytes = total_bytes.saturating_add(bytes);

        writeln!(
            writer,
            "{} ({}) — {} (>= {} ngày): {} file, {}",
            plan.target.name,
            plan.target.id,
            plan.target.root.display(),
            plan.older_than_days,
            count,
            ByteSize::b(bytes)
        )?;

        let limit = if verbose {
            count
        } else {
            count.min(DRY_RUN_PREVIEW_LIMIT)
        };
        for cand in &plan.candidates[..limit] {
            writeln!(
                writer,
                "  {} ({})",
                cand.path.display(),
                ByteSize::b(cand.size)
            )?;
        }
        if !verbose && count > DRY_RUN_PREVIEW_LIMIT {
            writeln!(
                writer,
                "  ... và {} file khác (dùng --verbose để xem hết)",
                count - DRY_RUN_PREVIEW_LIMIT
            )?;
        }
    }

    for (id, name) in empty_wildcard_rules {
        writeln!(writer, "{name} ({id}) — không tìm thấy thư mục khớp")?;
    }

    for skipped in skipped_rules {
        writeln!(
            writer,
            "{} ({}) — [BỎ QUA]: {}",
            skipped.name, skipped.id, skipped.reason
        )?;
    }

    if !skipped_roots.is_empty() {
        writeln!(writer, "\nRoot bị bỏ qua ({}):", skipped_roots.len())?;
        for (rule_id, sr) in skipped_roots {
            writeln!(writer, "  [{rule_id}] {}: {}", sr.path.display(), sr.reason)?;
        }
    }

    writeln!(
        writer,
        "\nTỔNG SẼ XÓA: {} file, {}",
        total_files,
        ByteSize::b(total_bytes)
    )?;
    writeln!(writer, "Chạy lại với --yes để xóa")?;
    Ok(())
}

/// In tổng kết sau khi xóa thật (`--yes`), gồm cả rule/root bị bỏ qua, target bị lỗi và nhóm file bị bỏ qua.
pub fn print_clean_summary(
    results: &[(&Target, TargetCleanOutcome)],
    empty_wildcard_rules: &[(String, String)],
    skipped_rules: &[SkippedRuleNotice],
    skipped_roots: &[(String, SkippedRoot)],
    mode: DeleteMode,
    verbose: bool,
) -> Result<()> {
    let mut stdout = io::stdout().lock();
    write_clean_summary(
        &mut stdout,
        results,
        empty_wildcard_rules,
        skipped_rules,
        skipped_roots,
        mode,
        verbose,
    )
}

pub fn write_clean_summary<W: Write>(
    writer: &mut W,
    results: &[(&Target, TargetCleanOutcome)],
    empty_wildcard_rules: &[(String, String)],
    skipped_rules: &[SkippedRuleNotice],
    skipped_roots: &[(String, SkippedRoot)],
    mode: DeleteMode,
    verbose: bool,
) -> Result<()> {
    let mut total_deleted_files: u64 = 0;
    let mut total_deleted_bytes: u64 = 0;
    let mut error_targets: usize = 0;
    let mut skipped_by_reason: HashMap<SkipReason, usize> = HashMap::new();

    for (target, outcome) in results {
        match outcome {
            TargetCleanOutcome::NotFound => {
                writeln!(
                    writer,
                    "{} ({}) — {}: không tồn tại",
                    target.name,
                    target.id,
                    target.root.display()
                )?;
            }
            TargetCleanOutcome::Skipped(reason) => {
                writeln!(
                    writer,
                    "{} ({}) — {} [BỎ QUA]: {}",
                    target.name,
                    target.id,
                    target.root.display(),
                    reason
                )?;
            }
            TargetCleanOutcome::Error(err) => {
                error_targets += 1;
                writeln!(
                    writer,
                    "{} ({}) — {} [LỖI]: {}",
                    target.name,
                    target.id,
                    target.root.display(),
                    err
                )?;
            }
            TargetCleanOutcome::Done(report) => {
                total_deleted_files += report.deleted_files;
                total_deleted_bytes = total_deleted_bytes.saturating_add(report.deleted_bytes);
                for entry in &report.skipped {
                    *skipped_by_reason.entry(entry.reason).or_insert(0) += 1;
                }

                writeln!(
                    writer,
                    "{} ({}) — {}: đã xóa {} file ({}), bỏ qua {} file",
                    target.name,
                    target.id,
                    target.root.display(),
                    report.deleted_files,
                    ByteSize::b(report.deleted_bytes),
                    report.skipped.len()
                )?;

                if verbose && !report.skipped.is_empty() {
                    for entry in &report.skipped {
                        writeln!(
                            writer,
                            "  [bỏ qua: {}] {} — {}",
                            skip_reason_label(entry.reason),
                            entry.path.display(),
                            entry.detail
                        )?;
                    }
                }
            }
        }
    }

    for (id, name) in empty_wildcard_rules {
        writeln!(writer, "{name} ({id}) — không tìm thấy thư mục khớp")?;
    }

    for skipped in skipped_rules {
        writeln!(
            writer,
            "{} ({}) — [BỎ QUA]: {}",
            skipped.name, skipped.id, skipped.reason
        )?;
    }

    if !skipped_roots.is_empty() {
        writeln!(writer, "\nRoot bị bỏ qua ({}):", skipped_roots.len())?;
        for (rule_id, sr) in skipped_roots {
            writeln!(writer, "  [{rule_id}] {}: {}", sr.path.display(), sr.reason)?;
        }
    }

    writeln!(
        writer,
        "\nTỔNG ĐÃ XÓA: {} file, {}",
        total_deleted_files,
        ByteSize::b(total_deleted_bytes)
    )?;

    let total_skipped: usize = skipped_by_reason.values().sum();
    if total_skipped > 0 {
        writeln!(writer, "BỊ BỎ QUA ({total_skipped} file):")?;
        for reason in [
            SkipReason::LockedOrPermission,
            SkipReason::ReparsePoint,
            SkipReason::OutsideRoot,
            SkipReason::ModifiedTooRecent,
            SkipReason::Other,
        ] {
            if let Some(&count) = skipped_by_reason.get(&reason) {
                writeln!(writer, "  - {}: {} file", skip_reason_label(reason), count)?;
            }
        }
    }

    if error_targets > 0 {
        writeln!(writer, "MỤC BỊ LỖI: {error_targets}")?;
    }

    if mode == DeleteMode::RecycleBin {
        writeln!(
            writer,
            "Dung lượng chỉ được giải phóng sau khi dọn Recycle Bin"
        )?;
    }

    Ok(())
}

/// In báo cáo kiểm kê file lớn ra stdout (chỉ đọc, không cộng tổng byte thu hồi).
pub fn print_large_files_report(report: &LargeFilesReport, verbose: bool) -> Result<()> {
    let mut stdout = io::stdout().lock();
    write_large_files_report(&mut stdout, report, verbose)
}

/// Ghi báo cáo kiểm kê file lớn ra một đầu ra triển khai `std::io::Write`.
pub fn write_large_files_report<W: Write>(
    writer: &mut W,
    report: &LargeFilesReport,
    verbose: bool,
) -> Result<()> {
    let min_size_label = ByteSize::b(report.min_size_bytes).display().iec();
    writeln!(
        writer,
        "Kiểm kê file lớn (chỉ đọc) — ổ hệ thống: {}:\\ | gốc: {} | ngưỡng: >= {} (logic) | tối đa: {} file/nhóm",
        report.system_drive,
        report.root.display(),
        min_size_label,
        report.top_per_group
    )?;
    writeln!(
        writer,
        "Lưu ý: Chỉ đo kích thước logic (logical size), không đo dung lượng chiếm đĩa thực tế (nén NTFS, file sparse, hard link) và không tính tổng dung lượng chắc chắn thu hồi."
    )?;
    writeln!(
        writer,
        "Giới hạn: Không kiểm tra handle tiến trình (thiếu dữ liệu handle không có nghĩa là file đang rảnh hoặc an toàn để xóa); bỏ qua reparse/junction/symlink, cloud placeholder, OneDrive, $Recycle.Bin và System Volume Information."
    )?;

    let mut total_matched_all: u64 = 0;

    for (idx, category) in LargeFileCategory::ALL.iter().enumerate() {
        let bucket = &report.buckets[category.index()];
        total_matched_all += bucket.total_matched;

        writeln!(writer)?;
        if bucket.total_matched == 0 {
            writeln!(
                writer,
                "[{}] {} (0 file >= {})",
                idx + 1,
                category.title(),
                min_size_label
            )?;
            writeln!(writer, "  (không có file đạt ngưỡng)")?;
            continue;
        }

        writeln!(
            writer,
            "[{}] {} (tổng {} file >= {}, hiển thị {})",
            idx + 1,
            category.title(),
            bucket.total_matched,
            min_size_label,
            bucket.items.len()
        )?;

        let size_labels: Vec<String> = bucket
            .items
            .iter()
            .map(|item| {
                format!(
                    "{} (logic)",
                    ByteSize::b(item.logical_bytes).display().iec()
                )
            })
            .collect();
        let size_w = size_labels
            .iter()
            .map(|s| s.chars().count())
            .max()
            .unwrap_or(0);

        for (item, size_label) in bucket.items.iter().zip(size_labels.iter()) {
            writeln!(
                writer,
                "  {:>size_w$} | {} | {}",
                size_label,
                item.path.display(),
                item.reason
            )?;
        }

        if bucket.total_matched > bucket.items.len() as u64 {
            writeln!(
                writer,
                "  ... còn {} file khác trong nhóm này (dùng --top để tăng số dòng hiển thị)",
                bucket.total_matched - bucket.items.len() as u64
            )?;
        }
    }

    let stats = &report.stats;
    writeln!(writer)?;
    writeln!(
        writer,
        "Tổng số file đạt ngưỡng (4 nhóm): {} file | đã duyệt: {} mục",
        total_matched_all, stats.scanned_entries
    )?;

    let mut skip_parts = Vec::new();
    if stats.access_denied_count > 0 {
        skip_parts.push(format!(
            "{} không đủ quyền truy cập (không cần quyền admin)",
            stats.access_denied_count
        ));
    }
    if stats.skipped_reparse_count > 0 {
        skip_parts.push(format!(
            "{} reparse/junction/symlink",
            stats.skipped_reparse_count
        ));
    }
    if stats.skipped_placeholder_count > 0 {
        skip_parts.push(format!(
            "{} cloud placeholder (offline/recall)",
            stats.skipped_placeholder_count
        ));
    }
    if stats.skipped_onedrive_count > 0 {
        skip_parts.push(format!("{} thư mục OneDrive", stats.skipped_onedrive_count));
    }
    if stats.skipped_recycle_bin_count > 0 {
        skip_parts.push(format!("{} $Recycle.Bin", stats.skipped_recycle_bin_count));
    }
    if stats.skipped_sys_vol_info_count > 0 {
        skip_parts.push(format!(
            "{} System Volume Information",
            stats.skipped_sys_vol_info_count
        ));
    }
    if stats.other_error_count > 0 {
        skip_parts.push(format!("{} lỗi đọc khác", stats.other_error_count));
    }

    if !skip_parts.is_empty() {
        if verbose {
            writeln!(writer, "Đã bỏ qua: {}", skip_parts.join(", "))?;
            if !report.skipped_details.is_empty() {
                writeln!(writer, "Chi tiết đường dẫn bị bỏ qua:")?;
                for (path, reason) in &report.skipped_details {
                    writeln!(writer, "  {} — {}", path.display(), reason)?;
                }
            }
            if stats.skipped_details_truncated > 0 {
                writeln!(
                    writer,
                    "  ... và {} mục bỏ qua khác đã được rút gọn",
                    stats.skipped_details_truncated
                )?;
            }
        } else {
            writeln!(
                writer,
                "Đã bỏ qua: {} (dùng --verbose để xem chi tiết)",
                skip_parts.join(", ")
            )?;
        }
    }

    Ok(())
}

/// Ghi log từng dòng `DELETED`/`SKIPPED` ngay khi xử lý từng file để Ctrl+C giữa chừng vẫn giữ log.
/// Đây là nơi GHI file duy nhất ngoài `delete.rs`, và chỉ được ghi trong `%LOCALAPPDATA%\cleanup\logs\`.
pub struct CleanLogger<W: Write> {
    writer: LineWriter<W>,
}

impl CleanLogger<File> {
    pub fn create_default(mode: DeleteMode) -> Result<(Self, PathBuf)> {
        let local_app_data = env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .context("Thiếu biến môi trường LOCALAPPDATA để ghi log")?;
        let log_dir = local_app_data.join("cleanup").join("logs");
        Self::create_in_dir(&log_dir, mode)
    }

    /// Tạo file log mới trong `log_dir` với tên `clean-<unix_ms>.log` dùng `create_new(true)`.
    /// Nếu trùng tên (2 lần chạy rơi cùng 1 ms), tự thêm hậu tố `-1`, `-2`... thay vì ghi đè.
    pub fn create_in_dir(log_dir: &Path, mode: DeleteMode) -> Result<(Self, PathBuf)> {
        let ts_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        Self::create_in_dir_at(log_dir, mode, ts_ms)
    }

    fn create_in_dir_at(log_dir: &Path, mode: DeleteMode, ts_ms: u128) -> Result<(Self, PathBuf)> {
        fs::create_dir_all(log_dir)
            .with_context(|| format!("Không tạo được thư mục log: {}", log_dir.display()))?;

        for attempt in 0..=MAX_LOG_COLLISION_RETRIES {
            let file_name = if attempt == 0 {
                format!("clean-{ts_ms}.log")
            } else {
                format!("clean-{ts_ms}-{attempt}.log")
            };
            let log_path = log_dir.join(file_name);
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&log_path)
            {
                Ok(file) => {
                    let logger = Self::from_writer(file, mode, ts_ms)?;
                    return Ok((logger, log_path));
                }
                Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
                Err(err) => {
                    return Err(err).with_context(|| {
                        format!("Không tạo được file log: {}", log_path.display())
                    });
                }
            }
        }

        bail!(
            "Không thể tạo file log duy nhất trong {} sau {} lần thử",
            log_dir.display(),
            MAX_LOG_COLLISION_RETRIES
        );
    }
}

impl<W: Write> CleanLogger<W> {
    pub fn from_writer(writer: W, mode: DeleteMode, timestamp_ms: u128) -> Result<Self> {
        let mut line_writer = LineWriter::new(writer);
        writeln!(line_writer, "timestamp_ms={timestamp_ms} mode={mode:?}")?;
        Ok(Self {
            writer: line_writer,
        })
    }

    pub fn log_rule_skipped(&mut self, rule_id: &str, reason: &str) {
        let _ = writeln!(self.writer, "[RULE:{rule_id}] skipped={reason}");
    }

    pub fn log_root_skipped(&mut self, rule_id: &str, skipped: &SkippedRoot) {
        let _ = writeln!(
            self.writer,
            "[RULE:{rule_id}] root_skipped={} reason={}",
            skipped.path.display(),
            skipped.reason
        );
    }

    pub fn log_target_start(&mut self, target: &Target) {
        let _ = writeln!(
            self.writer,
            "[TARGET:{}] root={}",
            target.id,
            target.root.display()
        );
    }

    pub fn log_target_not_found(&mut self, target: &Target) {
        let _ = writeln!(self.writer, "[TARGET:{}] not_found", target.id);
    }

    pub fn log_target_skipped(&mut self, target: &Target, reason: &str) {
        let _ = writeln!(
            self.writer,
            "[TARGET:{}] root={} skipped={}",
            target.id,
            target.root.display(),
            reason
        );
    }

    pub fn log_target_error(&mut self, target: &Target, err: &str) {
        let _ = writeln!(self.writer, "[TARGET:{}] error={}", target.id, err);
    }

    pub fn log_target_done(&mut self, target: &Target, report: &DeleteReport) {
        let _ = writeln!(
            self.writer,
            "[TARGET:{}] summary deleted_files={} deleted_bytes={} skipped={}",
            target.id,
            report.deleted_files,
            report.deleted_bytes,
            report.skipped.len()
        );
    }

    pub fn log_event(&mut self, event: DeleteEvent<'_>) {
        match event {
            DeleteEvent::Deleted(path) => {
                let _ = writeln!(self.writer, "DELETED\t{}", path.display());
            }
            DeleteEvent::Skipped(entry) => {
                let _ = writeln!(
                    self.writer,
                    "SKIPPED\t{}\t{}\t{}",
                    skip_reason_log_key(entry.reason),
                    entry.path.display(),
                    entry.detail
                );
            }
        }
    }

    pub fn flush(&mut self) {
        let _ = self.writer.flush();
    }

    #[cfg(test)]
    pub fn into_inner(self) -> Result<W> {
        self.writer
            .into_inner()
            .map_err(|e| anyhow::anyhow!("flush log thất bại: {}", e.error()))
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use tempfile::TempDir;

    use super::{CleanLogger, skip_reason_log_key};
    use crate::delete::{DeleteEvent, DeleteMode, SkipReason, SkippedEntry};

    #[test]
    fn consecutive_loggers_do_not_overwrite_each_other() {
        let dir = TempDir::new().expect("tạo tempdir log");

        let (mut log1, path1) =
            CleanLogger::create_in_dir(dir.path(), DeleteMode::Permanent).expect("tạo log 1");
        log1.log_event(DeleteEvent::Deleted(std::path::Path::new("first.tmp")));
        log1.flush();

        let (mut log2, path2) =
            CleanLogger::create_in_dir(dir.path(), DeleteMode::RecycleBin).expect("tạo log 2");
        log2.log_event(DeleteEvent::Deleted(std::path::Path::new("second.tmp")));
        log2.flush();

        assert_ne!(
            path1, path2,
            "2 lần chạy liên tiếp phải tạo 2 file khác nhau"
        );
        let content1 = fs::read_to_string(&path1).expect("đọc log 1");
        let content2 = fs::read_to_string(&path2).expect("đọc log 2");
        assert!(content1.contains("mode=Permanent"));
        assert!(content1.contains("first.tmp"));
        assert!(content2.contains("mode=RecycleBin"));
        assert!(content2.contains("second.tmp"));
    }

    #[test]
    fn same_millisecond_collision_uses_numeric_suffix_without_overwrite() {
        let dir = TempDir::new().expect("tạo tempdir log");
        let fixed_ts = 1_700_000_000_123u128;

        let (mut log1, path1) =
            CleanLogger::create_in_dir_at(dir.path(), DeleteMode::Permanent, fixed_ts)
                .expect("tạo log 1");
        log1.flush();

        let (mut log2, path2) =
            CleanLogger::create_in_dir_at(dir.path(), DeleteMode::RecycleBin, fixed_ts)
                .expect("tạo log 2");
        log2.flush();

        assert_eq!(path1, dir.path().join("clean-1700000000123.log"));
        assert_eq!(path2, dir.path().join("clean-1700000000123-1.log"));
        let content1 = fs::read_to_string(&path1).expect("đọc log 1");
        let content2 = fs::read_to_string(&path2).expect("đọc log 2");
        assert!(content1.contains("mode=Permanent"));
        assert!(content2.contains("mode=RecycleBin"));
    }

    #[test]
    fn log_uses_fixed_ascii_skip_reason_keys() {
        assert_eq!(
            skip_reason_log_key(SkipReason::LockedOrPermission),
            "locked"
        );
        assert_eq!(skip_reason_log_key(SkipReason::ReparsePoint), "reparse");
        assert_eq!(skip_reason_log_key(SkipReason::OutsideRoot), "outside_root");
        assert_eq!(
            skip_reason_log_key(SkipReason::ModifiedTooRecent),
            "modified"
        );
        assert_eq!(skip_reason_log_key(SkipReason::Other), "other");

        let mut logger = CleanLogger::from_writer(Vec::<u8>::new(), DeleteMode::RecycleBin, 12345)
            .expect("tạo logger");
        let entry = SkippedEntry {
            path: PathBuf::from(r"C:\Temp\a.tmp"),
            reason: SkipReason::OutsideRoot,
            detail: "ngoài thư mục gốc".to_string(),
        };
        logger.log_event(DeleteEvent::Skipped(&entry));
        let text = String::from_utf8(logger.into_inner().expect("inner")).expect("utf8");
        assert!(text.contains("SKIPPED\toutside_root\t"));
    }

    #[test]
    fn large_files_report_shows_logical_size_limits_and_no_reclaimable_total() {
        use crate::large_files::{
            CategoryBucket, LargeFileCategory, LargeFileEntry, LargeFilesReport, LargeFilesStats,
        };

        let mut buckets: [CategoryBucket; 4] = Default::default();
        buckets[LargeFileCategory::ManualReview.index()].push(
            LargeFileEntry {
                path: PathBuf::from(r"C:\Users\alice\Downloads\video_a.mp4"),
                logical_bytes: 600 * 1024 * 1024,
                category: LargeFileCategory::ManualReview,
                reason: "Tệp video/media ngoài vùng hệ thống/ứng dụng — cần tự kiểm tra",
            },
            10,
        );
        buckets[LargeFileCategory::ManualReview.index()].push(
            LargeFileEntry {
                path: PathBuf::from(r"C:\Users\alice\Downloads\video_hardlink.mp4"),
                logical_bytes: 600 * 1024 * 1024,
                category: LargeFileCategory::ManualReview,
                reason: "Tệp video/media ngoài vùng hệ thống/ứng dụng — cần tự kiểm tra",
            },
            10,
        );

        let report = LargeFilesReport {
            system_drive: 'C',
            root: PathBuf::from(r"C:\"),
            min_size_bytes: 512 * 1024 * 1024,
            top_per_group: 10,
            buckets,
            stats: LargeFilesStats {
                scanned_entries: 100,
                access_denied_count: 3,
                skipped_onedrive_count: 1,
                skipped_recycle_bin_count: 1,
                skipped_sys_vol_info_count: 1,
                ..Default::default()
            },
            skipped_details: vec![(
                PathBuf::from(r"C:\System Volume Information"),
                "System Volume Information (vùng khôi phục hệ thống)".to_string(),
            )],
        };

        let mut out = Vec::new();
        super::write_large_files_report(&mut out, &report, true).expect("ghi báo cáo");
        let text = String::from_utf8(out).expect("utf8");

        assert!(text.contains("kích thước logic"));
        assert!(text.contains("(logic)"));
        assert!(text.contains("thiếu dữ liệu handle không có nghĩa là file đang rảnh"));
        assert!(text.contains("tổng 2 file >= 512.0 MiB, hiển thị 2"));
        assert!(text.contains("3 không đủ quyền truy cập"));
        assert!(text.contains("1 thư mục OneDrive"));
        assert!(text.contains("1 $Recycle.Bin"));
        assert!(text.contains("1 System Volume Information"));
        assert!(
            !text.contains("1.2 GiB") && !text.contains("1.17 GiB"),
            "tuyệt đối không cộng gộp hard link thành tổng byte thu hồi: {text}"
        );
    }
}
