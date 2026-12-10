use std::collections::HashSet;
use std::env;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use bytesize::ByteSize;

use crate::config::{self, AncestorCheck, Rule};
use crate::delete::{self, DeleteMode};
use crate::large_files::{extract_absolute_disk_drive, format_display_path, normalize_for_compare};
use crate::process;
use crate::report::CleanLogger;
use crate::scan::{Candidate, collect_candidates};
use crate::{CleanTarget, prepare_clean_workload, query_processes_if_needed};

const SESSION_SCRIPT: &str = "[Console]::WriteLine(('{0}|{1}' -f (Get-Process -Id $PID -ErrorAction Stop).SessionId,[Environment]::UserInteractive))";
const DISK_SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
$drive = [IO.DriveInfo]::new($env:CLEANUP_INTERACTIVE_DRIVE + ':\')
[Console]::WriteLine(('{0}|{1}' -f $drive.AvailableFreeSpace,$drive.TotalSize))
"#;
const RECYCLE_SCRIPT: &str = r#"
$ErrorActionPreference = 'Stop'
$path = $env:CLEANUP_INTERACTIVE_DRIVE + ':\'
$drive = [IO.DriveInfo]::new($path)
if ($drive.DriveType -ne [IO.DriveType]::Fixed) { throw 'Recycle Bin requires a local fixed drive' }
$id = & (Join-Path $env:SystemRoot 'System32\mountvol.exe') $path /L
if ($LASTEXITCODE -ne 0) { throw 'Volume ID unavailable' }
$volumeKey = [regex]::Match(($id -join ''), '(?i)\{[0-9a-f-]{36}\}').Value
if (-not $volumeKey) { throw 'Volume ID unavailable' }
$bucket = 'Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket'
$policy = 'Software\Microsoft\Windows\CurrentVersion\Policies\Explorer'
$user = [Microsoft.Win32.Registry]::CurrentUser
$machine = [Microsoft.Win32.Registry]::LocalMachine
foreach ($entry in @(
    @($user.OpenSubKey($policy),'NoRecycleFiles'),
    @($machine.OpenSubKey($policy),'NoRecycleFiles'),
    @($user.OpenSubKey($bucket),'NukeOnDelete'),
    @($user.OpenSubKey($bucket + '\Volume\' + $volumeKey),'NukeOnDelete')
)) {
    if ($entry[0] -and $entry[0].GetValue($entry[1], 0) -ne 0) {
        [Console]::WriteLine('disabled')
        exit 0
    }
}
$settings = $user.OpenSubKey($bucket + '\Volume\' + $volumeKey)
$maxMiB = if ($settings) { $settings.GetValue('MaxCapacity', -1) } else { -1 }
if ($maxMiB -eq 0) { [Console]::WriteLine('disabled'); exit 0 }
if ($maxMiB -lt -1) { throw 'Invalid Recycle Bin capacity' }
[Console]::WriteLine($maxMiB)
"#;

#[derive(Clone, Copy)]
struct DiskSpace {
    available: u64,
    total: u64,
}

struct MenuItem {
    target_index: usize,
    candidate: Candidate,
}

struct Snapshot {
    targets: Vec<CleanTarget>,
    items: Vec<MenuItem>,
    notices: Vec<String>,
}

fn powershell(script: &str, drive: char) -> Result<String> {
    let windows = PathBuf::from(env::var_os("SystemRoot").context("Thiếu SystemRoot")?);
    let executable = windows.join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let mut command = Command::new(executable);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Keep PowerShell from changing the menu's console settings.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let output = command
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            script,
        ])
        .env("CLEANUP_INTERACTIVE_DRIVE", drive.to_string())
        .output()
        .context("Không chạy được Windows PowerShell")?;
    if !output.status.success() {
        bail!("Windows PowerShell không trả được thông tin hệ thống");
    }
    Ok(String::from_utf8(output.stdout)
        .context("Phản hồi Windows PowerShell không hợp lệ")?
        .trim()
        .to_owned())
}

fn check_desktop(drive: char) -> Result<()> {
    let output = powershell(SESSION_SCRIPT, drive).context("Không xác minh được phiên desktop")?;
    let session = output.split_once('|');
    if !session.is_some_and(|(id, interactive)| {
        id.parse::<u32>().is_ok_and(|id| id > 0) && interactive.eq_ignore_ascii_case("true")
    }) {
        bail!("Chế độ tương tác yêu cầu phiên desktop Windows đang đăng nhập");
    }
    Ok(())
}

fn disk_space(drive: char) -> Option<DiskSpace> {
    let output = powershell(DISK_SCRIPT, drive).ok()?;
    parse_disk_space(&output)
}

fn parse_disk_space(output: &str) -> Option<DiskSpace> {
    let (available, total) = output.split_once('|')?;
    let (available, total) = (available.parse().ok()?, total.parse().ok()?);
    (total > 0 && available <= total).then_some(DiskSpace { available, total })
}

fn recycle_capacity(drive: char) -> Result<Option<u64>> {
    let output =
        powershell(RECYCLE_SCRIPT, drive).context("Không xác minh được cài đặt Thùng rác")?;
    match output.as_str() {
        "disabled" => bail!("Thùng rác đang tắt trên ổ {drive}:"),
        "-1" => Ok(None),
        value => value
            .parse::<u64>()
            .ok()
            .filter(|size| *size > 0)
            .and_then(|size| size.checked_mul(1024 * 1024))
            .map(Some)
            .context("Giới hạn dung lượng Thùng rác không hợp lệ"),
    }
}

fn load_snapshot(rules: &[Rule], drive: char) -> Snapshot {
    let processes = query_processes_if_needed(rules);
    let resolved = config::resolve_rules(rules, processes.as_ref().map(Result::as_ref));
    let workload = prepare_clean_workload(&resolved);
    let mut notices: Vec<_> = workload
        .skipped_rules
        .into_iter()
        .map(|skip| format!("{} ({})", skip.name, skip.reason))
        .collect();
    for (id, root) in workload.skipped_roots {
        notices.push(format!("{id}: {} ({})", root.path.display(), root.reason));
    }

    let mut targets = workload.targets;
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    for (target_index, item) in targets.iter_mut().enumerate() {
        let target = &mut item.target;
        if extract_absolute_disk_drive(&target.root).ok() != Some(drive) {
            notices.push(format!("{} (ngoài ổ hệ thống)", target.name));
            continue;
        }
        match check_root(&target.root, drive) {
            Ok(Some(root)) => target.root = root,
            Ok(None) => continue,
            Err(err) => {
                notices.push(format!("{} ({err:#})", target.name));
                continue;
            }
        }
        let age = minimum_age(target.min_age_days);
        items.extend(
            collect_candidates(target, age)
                .into_iter()
                .filter(|candidate| seen.insert(normalize_for_compare(&candidate.path)))
                .map(|candidate| MenuItem {
                    target_index,
                    candidate,
                }),
        );
    }
    items.sort_unstable_by(|a, b| {
        b.candidate
            .size
            .cmp(&a.candidate.size)
            .then_with(|| a.candidate.path.cmp(&b.candidate.path))
    });
    Snapshot {
        targets,
        items,
        notices,
    }
}

fn check_root(root: &Path, drive: char) -> Result<Option<PathBuf>> {
    match config::check_ancestors_no_reparse(root) {
        AncestorCheck::NotFound => Ok(None),
        AncestorCheck::ExistsDir => {
            let checked = delete::checked_root(root)?;
            if extract_absolute_disk_drive(&checked).ok() != Some(drive) {
                bail!("ngoài ổ hệ thống");
            }
            Ok(Some(checked))
        }
        check => bail!("không xác minh được thư mục {} ({check:?})", root.display()),
    }
}

fn minimum_age(days: u64) -> Duration {
    Duration::from_secs(days.saturating_mul(86_400))
}

#[derive(Debug, PartialEq, Eq)]
enum MenuInput {
    Next,
    Previous,
    Refresh,
    Quit,
    Select(Vec<usize>),
}

fn parse_input(input: &str, start: usize, end: usize) -> Option<MenuInput> {
    match input.trim().to_ascii_lowercase().as_str() {
        "n" => Some(MenuInput::Next),
        "p" => Some(MenuInput::Previous),
        "r" => Some(MenuInput::Refresh),
        "q" => Some(MenuInput::Quit),
        selection => {
            let mut indices = Vec::new();
            for piece in selection.split(',') {
                let index = piece.trim().parse::<usize>().ok()?.checked_sub(1)?;
                if index < start || index >= end {
                    return None;
                }
                if !indices.contains(&index) {
                    indices.push(index);
                }
            }
            Some(MenuInput::Select(indices))
        }
    }
}

fn is_confirmation(input: &str) -> bool {
    input.trim().eq_ignore_ascii_case("yes")
}

fn allow_color() -> bool {
    env::var_os("NO_COLOR").is_none()
        && (env::var_os("WT_SESSION").is_some()
            || env::var_os("ANSICON").is_some()
            || env::var("ConEmuANSI").is_ok_and(|value| value.eq_ignore_ascii_case("ON")))
}

fn heading(out: &mut impl Write, text: &str, color: bool) -> io::Result<()> {
    if color {
        writeln!(out, "\x1b[1;36m{text}\x1b[0m")
    } else {
        writeln!(out, "{text}")
    }
}

fn size(bytes: u64) -> String {
    ByteSize::b(bytes).display().iec().to_string()
}

fn render_disk(out: &mut impl Write, drive: char, space: Option<DiskSpace>) -> io::Result<()> {
    if let Some(space) = space {
        let used = space.total - space.available;
        let bars = (u128::from(used) * 20 / u128::from(space.total)) as usize;
        writeln!(
            out,
            "Ổ {drive}: [{}{}] Trống {} / {}",
            "#".repeat(bars),
            "-".repeat(20 - bars),
            size(space.available),
            size(space.total),
        )
    } else {
        writeln!(out, "Ổ {drive}: Không đọc được dung lượng")
    }
}

fn render_page(
    out: &mut impl Write,
    snapshot: &Snapshot,
    page: usize,
    page_size: usize,
    drive: char,
    space: Option<DiskSpace>,
    color: bool,
) -> io::Result<(usize, usize)> {
    let start = page * page_size;
    let end = start.saturating_add(page_size).min(snapshot.items.len());
    heading(out, "\n── DỌN TƯƠNG TÁC · THÙNG RÁC ──", color)?;
    render_disk(out, drive, space)?;
    writeln!(
        out,
        "Trang {}/{} | {} file đủ điều kiện | Rules mặc định",
        page + 1,
        snapshot.items.len().div_ceil(page_size).max(1),
        snapshot.items.len()
    )?;
    for notice in snapshot.notices.iter().take(5) {
        writeln!(out, "  Bỏ qua: {notice}")?;
    }
    if snapshot.notices.len() > 5 {
        writeln!(
            out,
            "  Và {} mục khác bị bỏ qua.",
            snapshot.notices.len() - 5
        )?;
    }
    if start == end {
        writeln!(out, "Chưa có file đủ điều kiện.")?;
    } else {
        writeln!(
            out,
            "{:>5} | {:>11} | {:<16} | File",
            "STT", "Dung lượng", "Nhóm"
        )?;
        for (index, item) in snapshot.items[start..end].iter().enumerate() {
            let path = format_display_path(&item.candidate.path);
            let file = path
                .file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy();
            let group = &snapshot.targets[item.target_index].target.name;
            writeln!(
                out,
                "{:>5} | {:>11} | {:<16} | {file}",
                start + index + 1,
                size(item.candidate.size),
                group,
            )?;
            writeln!(out, "        {}", path.display())?;
        }
    }
    write!(
        out,
        "Chọn file (vd 1,2), n/p đổi trang, r quét lại, q thoát > "
    )?;
    out.flush()?;
    Ok((start, end))
}

fn confirm(
    input: &mut impl BufRead,
    out: &mut impl Write,
    snapshot: &Snapshot,
    indices: &[usize],
    color: bool,
) -> io::Result<Option<bool>> {
    heading(out, "\nFile sẽ chuyển vào Thùng rác", color)?;
    for &index in indices {
        let file = &snapshot.items[index].candidate;
        writeln!(
            out,
            "  {}. {} ({})",
            index + 1,
            format_display_path(&file.path).display(),
            size(file.size)
        )?;
    }
    write!(out, "Gõ yes rồi Enter để đồng ý. Enter trống để hủy > ")?;
    out.flush()?;
    let mut answer = String::new();
    if input.read_line(&mut answer)? == 0 {
        return Ok(None);
    }
    Ok(Some(is_confirmation(&answer)))
}

fn check_processes(item: &CleanTarget) -> Result<()> {
    if !item.skip_if_running.is_empty() {
        let running = process::running_processes().context("Không xác minh được tiến trình")?;
        let matches = process::find_running_matches(&item.skip_if_running, &running);
        if !matches.is_empty() {
            bail!("Tiến trình đang chạy: {}", matches.join(", "));
        }
    }
    Ok(())
}

fn perform_selection(
    out: &mut impl Write,
    snapshot: &Snapshot,
    indices: &[usize],
    drive: char,
    color: bool,
) -> Result<Option<DiskSpace>> {
    check_desktop(drive)?;
    let capacity = recycle_capacity(drive)?;
    let before = disk_space(drive);
    let (mut logger, log_path) = CleanLogger::create_default(DeleteMode::RecycleBin)?;
    let mut moved_count = 0;
    let mut moved_bytes = 0u64;
    let mut skipped_count = 0;
    heading(out, "\nKết quả", color)?;

    let mut groups = std::collections::BTreeMap::<usize, Vec<&Candidate>>::new();
    for &index in indices {
        let item = &snapshot.items[index];
        let candidate = &item.candidate;
        if capacity.is_some_and(|limit| candidate.size > limit) {
            let skipped = delete::SkippedEntry {
                path: candidate.path.clone(),
                reason: delete::SkipReason::Other,
                detail: "file vượt giới hạn dung lượng Thùng rác".into(),
            };
            logger.log_event(delete::DeleteEvent::Skipped(&skipped));
            writeln!(
                out,
                "Bỏ qua {}: {}",
                format_display_path(&skipped.path).display(),
                skipped.detail
            )?;
            skipped_count += 1;
        } else {
            groups.entry(item.target_index).or_default().push(candidate);
        }
    }

    for (index, candidates) in groups {
        let item = &snapshot.targets[index];
        let target = &item.target;
        logger.log_target_start(target);
        let result = check_processes(item).and_then(|()| {
            delete::recycle_selected(
                &candidates,
                &target.root,
                minimum_age(target.min_age_days),
                |event| logger.log_event(event),
            )
        });
        match result {
            Ok(report) => {
                logger.log_target_done(target, &report);
                moved_count += report.deleted_files;
                moved_bytes = moved_bytes.saturating_add(report.deleted_bytes);
                skipped_count += report.skipped.len();
                for skipped in report.skipped {
                    writeln!(
                        out,
                        "Bỏ qua {}: {}",
                        format_display_path(&skipped.path).display(),
                        skipped.detail
                    )?;
                }
            }
            Err(err) => {
                logger.log_target_skipped(target, &format!("{err:#}"));
                skipped_count += candidates.len();
                for candidate in candidates {
                    writeln!(
                        out,
                        "Bỏ qua {}: {err:#}",
                        format_display_path(&candidate.path).display()
                    )?;
                }
            }
        }
        logger.flush();
    }

    let after = disk_space(drive);
    writeln!(
        out,
        "Đã chuyển vào Thùng rác: {moved_count} file ({})",
        size(moved_bytes)
    )?;
    writeln!(out, "Bỏ qua: {skipped_count} file")?;
    let available = |space: Option<DiskSpace>| {
        space.map_or_else(|| "không đọc được".to_string(), |disk| size(disk.available))
    };
    writeln!(
        out,
        "Ổ {drive}: trống trước {} → sau {}",
        available(before),
        available(after)
    )?;
    if let (Some(before), Some(after)) = (before, after) {
        let change = i128::from(after.available) - i128::from(before.available);
        if change == 0 {
            writeln!(out, "Dung lượng trống thực tế giữ nguyên.")?;
        } else {
            writeln!(out, "Thay đổi dung lượng trống: {change:+} byte")?;
        }
    }
    writeln!(
        out,
        "File trong Thùng rác vẫn chiếm dung lượng. Log: {}",
        log_path.display()
    )?;
    out.flush()?;
    Ok(after)
}

pub(crate) fn run(only: Option<&str>, page_size: usize) -> Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    if !stdin.is_terminal() || !stdout.is_terminal() {
        bail!("Mở PowerShell hoặc Command Prompt trên desktop để dùng chế độ tương tác");
    }
    let drive = crate::large_files::resolve_system_drive_with(|key| env::var(key).ok())?;
    check_desktop(drive)?;

    let cfg = config::parse_rules_str(config::DEFAULT_RULES_TOML)?;
    config::validate_config(&cfg)?;
    let rules = config::filter_rules_by_id(cfg.rule, only)?;
    let (mut input, mut out) = (stdin.lock(), stdout.lock());
    let color = allow_color();
    writeln!(out, "Đang đọc danh sách file đủ điều kiện…")?;
    out.flush()?;
    let mut snapshot = load_snapshot(&rules, drive);
    let mut page = 0;
    let mut space = disk_space(drive);
    let mut line = String::new();

    loop {
        let (start, end) = render_page(&mut out, &snapshot, page, page_size, drive, space, color)?;
        line.clear();
        if input.read_line(&mut line)? == 0 {
            return Ok(());
        }
        match parse_input(&line, start, end) {
            Some(MenuInput::Quit) => return Ok(()),
            Some(MenuInput::Next) => page += usize::from(end < snapshot.items.len()),
            Some(MenuInput::Previous) => page = page.saturating_sub(1),
            Some(MenuInput::Refresh) => {
                snapshot = load_snapshot(&rules, drive);
                space = disk_space(drive);
                page = 0;
            }
            Some(MenuInput::Select(indices)) => {
                match confirm(&mut input, &mut out, &snapshot, &indices, color)? {
                    None => return Ok(()),
                    Some(false) => writeln!(out, "Đã hủy lựa chọn.")?,
                    Some(true) => {
                        match perform_selection(&mut out, &snapshot, &indices, drive, color) {
                            Ok(updated) => space = updated,
                            Err(err) => writeln!(out, "Không hoàn tất lượt dọn: {err:#}")?,
                        }
                        snapshot = load_snapshot(&rules, drive);
                        page = 0;
                    }
                }
            }
            None => writeln!(out, "Chọn số trên trang hiện tại hoặc nhập n, p, r, q.")?,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_uses_current_page_and_deduplicates() {
        assert_eq!(
            parse_input(" 4,3,4\n", 2, 4),
            Some(MenuInput::Select(vec![3, 2]))
        );
        for invalid in ["", "0", "1,3", "4,5", "3-4", "3,", "-1", "3,a"] {
            assert_eq!(parse_input(invalid, 2, 4), None, "{invalid}");
        }
    }

    #[test]
    fn confirmation_requires_yes() {
        assert!(is_confirmation(" YES\r\n"));
        for invalid in ["", "\n", "y", "yes,yes", "no"] {
            assert!(!is_confirmation(invalid));
        }
    }

    #[test]
    fn confirm_shows_full_selected_path_and_handles_eof() {
        let snapshot = Snapshot {
            targets: vec![],
            items: vec![MenuItem {
                target_index: 0,
                candidate: Candidate {
                    path: PathBuf::from(r"C:\cleanup\selected.dat"),
                    size: 42,
                    modified: std::time::SystemTime::UNIX_EPOCH,
                },
            }],
            notices: vec![],
        };
        let mut out = Vec::new();
        assert_eq!(
            confirm(&mut &b"\n"[..], &mut out, &snapshot, &[0], false).unwrap(),
            Some(false)
        );
        assert_eq!(
            confirm(&mut &b""[..], &mut out, &snapshot, &[0], false).unwrap(),
            None
        );
        assert!(
            String::from_utf8(out)
                .unwrap()
                .contains(r"C:\cleanup\selected.dat")
        );
    }

    #[test]
    fn malformed_or_unavailable_disk_read_is_not_reported_as_zero() {
        for invalid in ["", "100", "5|4", "0|0", "bad|30"] {
            assert!(parse_disk_space(invalid).is_none());
        }
        let disk = parse_disk_space("0|30").unwrap();
        assert_eq!(disk.available, 0);
        assert_eq!(disk.total, 30);
    }
}
