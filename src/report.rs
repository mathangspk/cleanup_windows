use std::io::{self, Write};

use anyhow::Result;
use bytesize::ByteSize;

use crate::scan::{ScanResult, ScanStatus};
use crate::targets::Target;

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
