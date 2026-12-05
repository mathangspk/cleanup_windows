use std::collections::HashMap;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, LineWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use bytesize::ByteSize;

use crate::delete::{DeleteEvent, DeleteMode, DeleteReport, SkipReason};
use crate::scan::{Candidate, ScanResult, ScanStatus};
use crate::targets::Target;

const DRY_RUN_PREVIEW_LIMIT: usize = 20;
const MAX_LOG_COLLISION_RETRIES: u32 = 1000;

pub struct CleanPlanItem<'a> {
    pub target: &'a Target,
    pub exists: bool,
    pub older_than_days: u64,
    pub candidates: Vec<Candidate>,
}

/// Kết quả xử lý từng target trong lượt `--yes`.
pub enum TargetCleanOutcome {
    NotFound,
    Done(DeleteReport),
    Error(String),
}

struct ReportRow<'a> {
    name: &'a str,
    path: String,
    files: String,
    size: String,
}

/// In báo cáo kết quả quét ra stdout dạng bảng.
pub fn print_report(results: &[(&Target, ScanResult)], verbose: bool) -> Result<()> {
    let mut stdout = io::stdout().lock();
    write_report(&mut stdout, results, verbose)
}

/// Ghi báo cáo kết quả quét ra một đầu ra bất kỳ triển khai `std::io::Write`.
pub fn write_report<W: Write>(
    writer: &mut W,
    results: &[(&Target, ScanResult)],
    verbose: bool,
) -> Result<()> {
    let rows: Vec<ReportRow<'_>> = results
        .iter()
        .map(|(target, res)| {
            let (files, size) = match res.status {
                ScanStatus::Ok => (res.files.to_string(), ByteSize::b(res.bytes).to_string()),
                ScanStatus::NotFound => ("-".to_string(), "không tồn tại".to_string()),
            };

            ReportRow {
                name: &target.name,
                path: target.root.display().to_string(),
                files,
                size,
            }
        })
        .collect();

    let total_files: u64 = results
        .iter()
        .filter(|(_, res)| res.status == ScanStatus::Ok)
        .map(|(_, res)| res.files)
        .sum();

    let total_bytes: u64 = results
        .iter()
        .filter(|(_, res)| res.status == ScanStatus::Ok)
        .map(|(_, res)| res.bytes)
        .sum();

    let total_files_str = total_files.to_string();
    let total_size_str = ByteSize::b(total_bytes).to_string();

    let header_name = "Tên";
    let header_path = "Đường dẫn";
    let header_files = "Số file";
    let header_size = "Dung lượng";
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

    let total_errors: usize = results.iter().map(|(_, res)| res.errors.len()).sum();
    if total_errors > 0 {
        writeln!(writer)?;
        if verbose {
            writeln!(writer, "{total_errors} mục không đọc được:")?;
            for (target, res) in results {
                for (path, err) in &res.errors {
                    writeln!(writer, "  [{}] {}: {}", target.id, path.display(), err)?;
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
pub fn print_dry_run_report(plans: &[CleanPlanItem<'_>], verbose: bool) -> Result<()> {
    let mut stdout = io::stdout().lock();
    let mut total_files: usize = 0;
    let mut total_bytes: u64 = 0;

    writeln!(stdout, "[DRY-RUN] Chưa xóa file nào.\n")?;
    for plan in plans {
        if !plan.exists {
            writeln!(
                stdout,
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
            stdout,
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
                stdout,
                "  {} ({})",
                cand.path.display(),
                ByteSize::b(cand.size)
            )?;
        }
        if !verbose && count > DRY_RUN_PREVIEW_LIMIT {
            writeln!(
                stdout,
                "  ... và {} file khác (dùng --verbose để xem hết)",
                count - DRY_RUN_PREVIEW_LIMIT
            )?;
        }
    }

    writeln!(
        stdout,
        "\nTỔNG SẼ XÓA: {} file, {}",
        total_files,
        ByteSize::b(total_bytes)
    )?;
    writeln!(stdout, "Chạy lại với --yes để xóa")?;
    Ok(())
}

/// In tổng kết sau khi xóa thật (`--yes`), gồm cả target bị lỗi và nhóm file bị bỏ qua theo lý do.
pub fn print_clean_summary(
    results: &[(&Target, TargetCleanOutcome)],
    mode: DeleteMode,
    verbose: bool,
) -> Result<()> {
    let mut stdout = io::stdout().lock();
    let mut total_deleted_files: u64 = 0;
    let mut total_deleted_bytes: u64 = 0;
    let mut error_targets: usize = 0;
    let mut skipped_by_reason: HashMap<SkipReason, usize> = HashMap::new();

    for (target, outcome) in results {
        match outcome {
            TargetCleanOutcome::NotFound => {
                writeln!(
                    stdout,
                    "{} ({}) — {}: không tồn tại",
                    target.name,
                    target.id,
                    target.root.display()
                )?;
            }
            TargetCleanOutcome::Error(err) => {
                error_targets += 1;
                writeln!(stdout, "{} ({}) — [LỖI]: {}", target.name, target.id, err)?;
            }
            TargetCleanOutcome::Done(report) => {
                total_deleted_files += report.deleted_files;
                total_deleted_bytes = total_deleted_bytes.saturating_add(report.deleted_bytes);
                for entry in &report.skipped {
                    *skipped_by_reason.entry(entry.reason).or_insert(0) += 1;
                }

                writeln!(
                    stdout,
                    "{} ({}): đã xóa {} file ({}), bỏ qua {} file",
                    target.name,
                    target.id,
                    report.deleted_files,
                    ByteSize::b(report.deleted_bytes),
                    report.skipped.len()
                )?;

                if verbose && !report.skipped.is_empty() {
                    for entry in &report.skipped {
                        writeln!(
                            stdout,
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

    writeln!(
        stdout,
        "\nTỔNG ĐÃ XÓA: {} file, {}",
        total_deleted_files,
        ByteSize::b(total_deleted_bytes)
    )?;

    let total_skipped: usize = skipped_by_reason.values().sum();
    if total_skipped > 0 {
        writeln!(stdout, "BỊ BỎ QUA ({total_skipped} file):")?;
        for reason in [
            SkipReason::LockedOrPermission,
            SkipReason::ReparsePoint,
            SkipReason::OutsideRoot,
            SkipReason::ModifiedTooRecent,
            SkipReason::Other,
        ] {
            if let Some(&count) = skipped_by_reason.get(&reason) {
                writeln!(stdout, "  - {}: {} file", skip_reason_label(reason), count)?;
            }
        }
    }

    if error_targets > 0 {
        writeln!(stdout, "MỤC BỊ LỖI: {error_targets}")?;
    }

    if mode == DeleteMode::RecycleBin {
        writeln!(
            stdout,
            "Dung lượng chỉ được giải phóng sau khi dọn Recycle Bin"
        )?;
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

        // Hai lần tạo liên tiếp trong cùng thư mục tạm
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
}
