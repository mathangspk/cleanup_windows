use std::env;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};
use bytesize::ByteSize;

use crate::large_files::{
    extract_absolute_disk_drive, format_display_path, resolve_system_drive_with,
};

const READER: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/disk_usage_windows.dll"));
const POWERSHELL_SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = New-Object Text.UTF8Encoding($false)
$payload = New-Object IO.MemoryStream
[Console]::OpenStandardInput().CopyTo($payload)
try {
    [void][Reflection.Assembly]::Load($payload.ToArray())
    [CleanupDiskUsage]::Scan($env:CLEANUP_USAGE_PATH, $env:CLEANUP_USAGE_WINDOWS)
} catch {
    [Console]::Error.WriteLine($_.Exception.GetBaseException().Message)
    exit 1
}
"#;

#[derive(Debug)]
struct UsageEntry {
    name: String,
    bytes: u64,
    files: u64,
    unreadable: u64,
    skipped: u64,
}

struct UsageReport {
    entries: Vec<UsageEntry>,
    total: u64,
    free: u64,
}

fn scan_path(path: Option<&Path>, drive: char) -> Result<PathBuf> {
    let Some(path) = path else {
        return Ok(PathBuf::from(format!(r"{drive}:\")));
    };
    if extract_absolute_disk_drive(path)? != drive {
        bail!("Lệnh disk-usage chỉ hỗ trợ ổ hệ thống ({drive}:)");
    }
    // Parse the original path before dropping the verbatim prefix.
    let display = format_display_path(path);
    let mut result = PathBuf::from(format!(r"{drive}:\"));
    for part in display.components().skip(2) {
        if let Component::Normal(name) = part {
            if name.to_string_lossy().contains(':') {
                bail!("Đường dẫn thư mục không hợp lệ: {}", display.display());
            }
            result.push(name);
        }
    }
    Ok(result)
}

fn read_usage(path: &Path, windows: &Path, windows_folder: &str) -> Result<UsageReport> {
    let executable = windows.join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let mut command = Command::new(executable);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            POWERSHELL_SCRIPT,
        ])
        .env("CLEANUP_USAGE_PATH", path)
        .env("CLEANUP_USAGE_WINDOWS", windows_folder)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Không khởi động được Windows PowerShell để đọc dung lượng")?;
    let send = child
        .stdin
        .take()
        .context("Không mở được cổng nhập của bộ đọc dung lượng")?
        .write_all(READER);
    let output = child
        .wait_with_output()
        .context("Không nhận được kết quả từ bộ đọc dung lượng")?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        bail!(
            "Không đọc được dung lượng của {}. {}",
            path.display(),
            error.trim()
        );
    }
    send.context("Không gửi được bộ đọc dung lượng tới Windows PowerShell")?;
    parse_report(&String::from_utf8(output.stdout).context("Kết quả quét không phải UTF-8")?)
}

fn parse_report(output: &str) -> Result<UsageReport> {
    let mut entries = Vec::new();
    let mut volume = None;
    for line in output.lines() {
        let fields: Vec<_> = line.splitn(6, '\t').collect();
        match fields.as_slice() {
            ["entry", bytes, files, unreadable, skipped, name] if volume.is_none() => {
                entries.push(UsageEntry {
                    name: (*name).to_owned(),
                    bytes: bytes.parse()?,
                    files: files.parse()?,
                    unreadable: unreadable.parse()?,
                    skipped: skipped.parse()?,
                });
            }
            ["volume", total, free] if volume.is_none() => {
                volume = Some((total.parse::<u64>()?, free.parse::<u64>()?));
            }
            _ => bail!("Bộ đọc dung lượng trả về dữ liệu không hợp lệ"),
        }
    }
    let (total, free) = volume.context("Bộ đọc không trả về dung lượng ổ đĩa")?;
    if total == 0 || free > total {
        bail!("Dung lượng ổ đĩa không hợp lệ");
    }
    Ok(UsageReport {
        entries,
        total,
        free,
    })
}

fn is_system_entry(name: &str, windows_folder: &str) -> bool {
    name.eq_ignore_ascii_case(windows_folder)
        || matches!(
            name.to_ascii_lowercase().as_str(),
            "pagefile.sys"
                | "hiberfil.sys"
                | "swapfile.sys"
                | "recovery"
                | "system volume information"
                | "$winreagent"
                | "boot"
                | "bootmgr"
                | "bootnxt"
                | "dumpstack.log"
                | "dumpstack.log.tmp"
        )
}

fn size(bytes: u64) -> String {
    ByteSize::b(bytes).display().iec().to_string()
}

fn share_of_used(bytes: u64, used: u64) -> String {
    let sized = size(bytes);
    if used == 0 {
        return sized;
    }
    format!("{sized} ({:.1}%)", bytes as f64 * 100.0 / used as f64)
}

fn render(
    out: &mut impl Write,
    path: &Path,
    mut report: UsageReport,
    windows_folder: &str,
    top: usize,
) -> io::Result<()> {
    let used = report.total - report.free;
    let counted: u64 = report.entries.iter().map(|row| row.bytes).sum();
    let unreadable: u64 = report.entries.iter().map(|row| row.unreadable).sum();
    let skipped: u64 = report.entries.iter().map(|row| row.skipped).sum();
    let files: u64 = report.entries.iter().map(|row| row.files).sum();
    let is_drive_root = path.parent().is_none();

    writeln!(out, "\n── DUNG LƯỢNG THEO THƯ MỤC ──")?;
    writeln!(out, "Vị trí quét  {}", path.display())?;
    writeln!(
        out,
        "Ổ đĩa        Đã dùng {} / {} · Trống {}",
        size(used),
        size(report.total),
        size(report.free)
    )?;
    writeln!(out, "Đã thống kê  {} trong {files} file", size(counted))?;
    if is_drive_root {
        let system: u64 = report
            .entries
            .iter()
            .filter(|row| is_system_entry(&row.name, windows_folder))
            .map(|row| row.bytes)
            .sum();
        writeln!(
            out,
            "Nhóm Windows và hệ thống  {}",
            share_of_used(system, used)
        )?;
        writeln!(
            out,
            "Các nhóm ngoài Windows    {}",
            share_of_used(counted - system, used)
        )?;
        if let Some(unclassified) = used.checked_sub(counted) {
            writeln!(
                out,
                "Chênh lệch chưa phân loại  {}",
                share_of_used(unclassified, used)
            )?;
        } else {
            writeln!(
                out,
                "Số đo theo thư mục cao hơn số đo ổ đĩa {} khi đối chiếu.",
                size(counted - used)
            )?;
        }
    }

    report
        .entries
        .sort_unstable_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.name.cmp(&b.name)));
    if report.entries.is_empty() {
        writeln!(out, "\nThư mục trống.")?;
    } else {
        writeln!(out, "\n{:>12} | Thư mục hoặc file trực tiếp", "Trên ổ")?;
        for row in report.entries.iter().take(top) {
            write!(out, "{:>12} | {}", size(row.bytes), row.name)?;
            if row.unreadable != 0 || row.skipped != 0 {
                write!(out, "  ({} mục bỏ qua)", row.unreadable + row.skipped)?;
            }
            writeln!(out)?;
        }
        if report.entries.len() > top {
            let remaining = &report.entries[top..];
            let bytes = remaining.iter().map(|row| row.bytes).sum();
            writeln!(
                out,
                "{:>12} | {} dòng còn lại",
                size(bytes),
                remaining.len()
            )?;
        }
    }
    writeln!(
        out,
        "\nKhông đọc được: {unreadable} thư mục. Bỏ qua: {skipped} liên kết hoặc mục cần tải."
    )?;
    Ok(())
}

pub(crate) fn run(path: Option<&Path>, top: usize) -> Result<()> {
    let drive = resolve_system_drive_with(|key| env::var(key).ok())?;
    let path = scan_path(path, drive)?;
    let windows = PathBuf::from(env::var_os("SystemRoot").context("Thiếu biến SystemRoot")?);
    let windows_folder = windows
        .file_name()
        .and_then(|name| name.to_str())
        .context("Tên thư mục Windows không hợp lệ")?;
    eprintln!("Đang đọc dung lượng {}…", path.display());
    let report = read_usage(&path, &windows, windows_folder)?;
    render(&mut io::stdout().lock(), &path, report, windows_folder, top)?;
    Ok(())
}
