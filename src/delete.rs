//! NƠI DUY NHẤT trong toàn bộ chương trình được phép xóa file và thư mục rỗng.
//!
//! # Giới hạn đã biết (CE1 trong `docs/invariants.md`)
//! Kiểm tra đường dẫn và xóa (`remove_file` / `trash::delete`) là hai bước tách rời nên có khe
//! TOCTOU ở giữa. Chấp nhận ở v0.2 vì chỉ xóa trong thư mục của chính user (`%TEMP%`, `%LOCALAPPDATA%\...`).
//! KHÔNG được dùng module này cho thư mục mà user khác ghi được (như `C:\Windows\Temp` ở v0.4).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use std::{env, fs, io};

use anyhow::{Context, Result, bail};

use crate::config::{AncestorCheck, check_ancestors_no_reparse};
use crate::scan::{Candidate, is_old_enough};

#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
const PROGRESS_INTERVAL: usize = 200;

/// Cấm chính các thư mục này (con như `%LOCALAPPDATA%\CrashDumps`, `%TEMP%` vẫn được phép).
const FORBIDDEN_EXACT_ENVS: &[&str] = &["USERPROFILE", "APPDATA", "LOCALAPPDATA"];
/// Cấm cả cây con; gồm `%OneDrive*%` vì Known Folder Move dời Documents/Desktop vào đây (CE10).
const FORBIDDEN_TREE_ENVS: &[&str] = &[
    "SystemRoot",
    "ProgramFiles",
    "ProgramFiles(x86)",
    "ProgramData",
    "OneDrive",
    "OneDriveConsumer",
    "OneDriveCommercial",
];
/// Thư mục cá nhân dưới `%USERPROFILE%` (cấm cả cây con).
const FORBIDDEN_USER_SUBDIRS: &[&str] = &[
    "Documents",
    "Desktop",
    "Downloads",
    "Pictures",
    "Videos",
    "Music",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteMode {
    DryRun,
    RecycleBin,
    Permanent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SkipReason {
    LockedOrPermission,
    ReparsePoint,
    OutsideRoot,
    ModifiedTooRecent,
    Other,
}

#[derive(Debug, Clone)]
pub struct SkippedEntry {
    pub path: PathBuf,
    pub reason: SkipReason,
    pub detail: String,
}

#[derive(Debug, Default)]
pub struct DeleteReport {
    pub deleted_files: u64,
    pub deleted_bytes: u64,
    pub skipped: Vec<SkippedEntry>,
}

/// Sự kiện phát ra ngay sau khi xử lý từng file để ghi log theo thời gian thực.
pub enum DeleteEvent<'a> {
    Deleted(&'a Path),
    Skipped(&'a SkippedEntry),
}

/// Hạ ASCII `A-Z` theo UTF-16 trên Windows để so không phân biệt hoa/thường, tránh lệch UTF-8 (CE3).
fn ascii_lower(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::{OsStrExt, OsStringExt};
        let lower = |c: u16| c + u16::from((65..=90).contains(&c)) * 32;
        PathBuf::from(std::ffi::OsString::from_wide(
            &path
                .as_os_str()
                .encode_wide()
                .map(lower)
                .collect::<Vec<_>>(),
        ))
    }
    #[cfg(not(windows))]
    PathBuf::from(path.to_string_lossy().to_ascii_lowercase())
}

/// Kiểm tra `path` nằm **thực sự bên trong** `root` (cả hai ĐÃ canonical, gồm `\\?\` — CE5).
/// Dùng `Path::starts_with` (so theo component) để `C:\Temp2\x` không khớp `C:\Temp` (CE4).
pub(crate) fn is_strictly_within(path: &Path, root: &Path) -> bool {
    let (p, r) = (ascii_lower(path), ascii_lower(root));
    p != r && p.starts_with(&r)
}

/// Chặn gốc mọi ổ đĩa (`parent().is_none()`), thư mục cấm, cây cấm, và mọi TỔ TIÊN của thư mục cấm (CE11).
pub(crate) fn is_forbidden(root: &Path, exact: &[PathBuf], trees: &[PathBuf]) -> bool {
    let norm = ascii_lower(root);
    root.parent().is_none()
        || exact
            .iter()
            .any(|p| ascii_lower(p) == norm || is_strictly_within(p, root))
        || trees.iter().any(|p| {
            ascii_lower(p) == norm || is_strictly_within(root, p) || is_strictly_within(p, root)
        })
}

/// Canonicalize từng thư mục cấm tồn tại để chặn lỗ hổng tên ngắn 8.3 (CE6); bỏ qua mục không tồn tại.
pub(crate) fn resolve_forbidden_lists_with<F: Fn(&str) -> Option<PathBuf>>(
    get_env: F,
) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let canon = |p: PathBuf| fs::canonicalize(p).ok();
    let exact = FORBIDDEN_EXACT_ENVS
        .iter()
        .filter_map(|k| get_env(k).and_then(canon))
        .collect();
    let mut trees: Vec<_> = FORBIDDEN_TREE_ENVS
        .iter()
        .filter_map(|k| get_env(k).and_then(canon))
        .collect();
    if let Some(prof) = get_env("USERPROFILE") {
        trees.extend(
            FORBIDDEN_USER_SUBDIRS
                .iter()
                .filter_map(|s| canon(prof.join(s))),
        );
    }
    (exact, trees)
}

/// Kiểm tra symlink hoặc Windows `FILE_ATTRIBUTE_REPARSE_POINT` (0x400) không cần `unsafe`.
fn is_reparse_point(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    if (std::os::windows::fs::MetadataExt::file_attributes(meta) & FILE_ATTRIBUTE_REPARSE_POINT)
        != 0
    {
        return true;
    }
    meta.file_type().is_symlink()
}

fn is_locked_io(e: &io::Error) -> SkipReason {
    if e.kind() == io::ErrorKind::PermissionDenied || matches!(e.raw_os_error(), Some(32 | 33)) {
        SkipReason::LockedOrPermission
    } else {
        SkipReason::Other
    }
}

fn is_locked_trash(e: &trash::Error) -> SkipReason {
    match e {
        trash::Error::CouldNotAccess { .. } => SkipReason::LockedOrPermission,
        trash::Error::Os { code, .. }
            if matches!(
                *code as u32,
                0x8027_0021 | 0x8027_0026 | 0x8027_0027 | 0x8007_0005 | 32 | 33
            ) =>
        {
            SkipReason::LockedOrPermission
        }
        _ => SkipReason::Other,
    }
}

/// Kiểm tra lại đường dẫn và metadata ngay trước khi xóa.
fn validate_candidate(
    cand: &Candidate,
    canon_root: &Path,
    older_than: Duration,
    match_size: bool,
) -> std::result::Result<(PathBuf, u64), (SkipReason, String)> {
    // 3a. Dùng symlink_metadata (không theo liên kết) để đọc trạng thái thật ngay trước khi xóa.
    let meta = fs::symlink_metadata(&cand.path).map_err(|e| (is_locked_io(&e), e.to_string()))?;
    // 3b. Chặn symlink/reparse point và mục không phải file thường để không xóa xuyên ra ngoài.
    if is_reparse_point(&meta) {
        return Err((SkipReason::ReparsePoint, "symlink/reparse point".into()));
    }
    if !meta.is_file() {
        return Err((SkipReason::Other, "không phải file thường".into()));
    }
    // 3c. Canonicalize từng file để bắt trường hợp thư mục cha bị tráo thành junction sau lập kế hoạch.
    let canon_file = fs::canonicalize(&cand.path)
        .ok()
        .filter(|p| is_strictly_within(p, canon_root))
        .ok_or_else(|| (SkipReason::OutsideRoot, "ngoài thư mục gốc".into()))?;
    // 3d. Kiểm tra lại mtime: bỏ qua nếu file vừa bị sửa hoặc mtime bất thường (tương lai/<1970, CE8).
    if (match_size && meta.len() != cand.size)
        || !meta
            .modified()
            .is_ok_and(|t| t == cand.modified && is_old_enough(t, SystemTime::now(), older_than))
    {
        return Err((
            SkipReason::ModifiedTooRecent,
            "file đã thay đổi hoặc mtime bất thường".into(),
        ));
    }
    Ok((canon_file, meta.len()))
}

fn recycle_file(path: &Path) -> std::result::Result<(), (SkipReason, String)> {
    trash::delete(path).map_err(|e| (is_locked_trash(&e), e.to_string()))
}

fn delete_one(
    cand: &Candidate,
    canon_root: &Path,
    older_than: Duration,
    mode: DeleteMode,
) -> std::result::Result<(PathBuf, u64), (SkipReason, String)> {
    let (canon_file, len) = validate_candidate(cand, canon_root, older_than, false)?;
    match mode {
        DeleteMode::RecycleBin => recycle_file(&canon_file)?,
        DeleteMode::Permanent => {
            fs::remove_file(&canon_file).map_err(|e| (is_locked_io(&e), e.to_string()))?
        }
        DeleteMode::DryRun => {
            return Err((SkipReason::Other, "không xóa ở chế độ dry-run".into()));
        }
    }
    Ok((canon_file, len))
}

pub(crate) fn checked_root(target_root: &Path) -> Result<PathBuf> {
    // 1. Chuẩn hóa root một lần để mọi so sánh đều trên dạng canonical `\\?\` (CE5, CE6).
    let canon_root = fs::canonicalize(target_root)
        .with_context(|| format!("Không thể chuẩn hóa thư mục gốc: {}", target_root.display()))?;
    let (exact, trees) = resolve_forbidden_lists_with(|k| {
        env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from)
    });
    // Chặn tuyệt đối thư mục hệ thống / dữ liệu cá nhân / OneDrive và tổ tiên của chúng (CE10, CE11).
    if is_forbidden(&canon_root, &exact, &trees) {
        bail!(
            "Từ chối xóa: thư mục gốc nằm trong danh sách cấm ({})",
            canon_root.display()
        );
    }
    Ok(canon_root)
}

/// Chỉ chuyển các file đã chọn vào Thùng rác. Không dọn các thư mục cha rỗng.
pub(crate) fn recycle_selected(
    candidates: &[&Candidate],
    snapshot_root: &Path,
    older_than: Duration,
    on_event: impl FnMut(DeleteEvent<'_>),
) -> Result<DeleteReport> {
    recycle_selected_with(
        candidates,
        snapshot_root,
        older_than,
        on_event,
        recycle_file,
    )
}

fn recycle_selected_with(
    candidates: &[&Candidate],
    snapshot_root: &Path,
    older_than: Duration,
    mut on_event: impl FnMut(DeleteEvent<'_>),
    mut recycle: impl FnMut(&Path) -> std::result::Result<(), (SkipReason, String)>,
) -> Result<DeleteReport> {
    if check_ancestors_no_reparse(snapshot_root) != AncestorCheck::ExistsDir
        || checked_root(snapshot_root)? != snapshot_root
    {
        bail!("Thư mục gốc đã thay đổi hoặc không còn đọc được");
    }

    let mut report = DeleteReport::default();
    for candidate in candidates {
        let result = selected_metadata(candidate, snapshot_root, older_than)
            .and_then(|(path, len)| recycle(&path).map(|()| len));
        match result {
            Ok(len) => {
                report.deleted_files += 1;
                report.deleted_bytes = report.deleted_bytes.saturating_add(len);
                on_event(DeleteEvent::Deleted(&candidate.path));
            }
            Err((reason, detail)) => {
                let entry = SkippedEntry {
                    path: candidate.path.clone(),
                    reason,
                    detail,
                };
                on_event(DeleteEvent::Skipped(&entry));
                report.skipped.push(entry);
            }
        }
    }
    Ok(report)
}

fn selected_metadata(
    candidate: &Candidate,
    root: &Path,
    older_than: Duration,
) -> std::result::Result<(PathBuf, u64), (SkipReason, String)> {
    if !is_strictly_within(&candidate.path, root) {
        return Err((SkipReason::OutsideRoot, "ngoài thư mục gốc".into()));
    }
    let parent = candidate.path.parent().unwrap_or(root);
    match check_ancestors_no_reparse(parent) {
        AncestorCheck::ExistsDir => validate_candidate(candidate, root, older_than, true),
        AncestorCheck::ReparsePoint { component } => Err((
            SkipReason::ReparsePoint,
            format!("thư mục cha là reparse point: {}", component.display()),
        )),
        _ => Err((SkipReason::Other, "không xác minh được thư mục cha".into())),
    }
}

/// Thực thi xóa an toàn và gọi `on_event` ngay sau mỗi file (phục vụ ghi log tức thời).
pub fn execute_with_hook<F: FnMut(DeleteEvent<'_>)>(
    candidates: &[Candidate],
    target_root: &Path,
    older_than: Duration,
    mode: DeleteMode,
    mut on_event: F,
) -> Result<DeleteReport> {
    let canon_root = checked_root(target_root)?;
    // 2. DryRun tuyệt đối không sửa/xóa bất kỳ file hay thư mục nào (I6).
    if mode == DeleteMode::DryRun {
        return Ok(DeleteReport::default());
    }

    // Chụp trước tập thư mục cha đủ cũ (xóa file bên trong sẽ làm NTFS cập nhật mtime thư mục).
    let (snap_now, mut dir_checked, mut old_dirs) =
        (SystemTime::now(), HashSet::new(), HashSet::new());
    for cand in candidates {
        let mut cur = cand.path.parent();
        while let Some(d) = cur {
            if !dir_checked.insert(d.to_path_buf()) {
                break;
            }
            if let Ok(m) = fs::symlink_metadata(d)
                && m.is_dir()
                && !is_reparse_point(&m)
                && m.modified()
                    .is_ok_and(|t| is_old_enough(t, snap_now, older_than))
                && let Ok(cd) = fs::canonicalize(d)
                && is_strictly_within(&cd, &canon_root)
            {
                old_dirs.insert(cd);
            }
            cur = d.parent();
        }
    }

    let (mut report, mut dirs_to_prune, total) =
        (DeleteReport::default(), HashSet::new(), candidates.len());
    for (idx, cand) in candidates.iter().enumerate() {
        match delete_one(cand, &canon_root, older_than, mode) {
            Ok((canon_file, len)) => {
                report.deleted_files += 1;
                report.deleted_bytes = report.deleted_bytes.saturating_add(len);
                on_event(DeleteEvent::Deleted(&cand.path));
                let mut cur = canon_file.parent();
                while let Some(d) = cur.filter(|d| is_strictly_within(d, &canon_root)) {
                    if !dirs_to_prune.insert(d.to_path_buf()) {
                        break;
                    }
                    cur = d.parent();
                }
            }
            Err((reason, detail)) => {
                let entry = SkippedEntry {
                    path: cand.path.clone(),
                    reason,
                    detail,
                };
                on_event(DeleteEvent::Skipped(&entry));
                report.skipped.push(entry);
            }
        }
        if (idx + 1) % PROGRESS_INTERVAL == 0 {
            eprintln!("  Đã xử lý {}/{total}...", idx + 1);
        }
    }

    // 4. Dọn thư mục rỗng từ dưới lên chỉ bằng `remove_dir` (không xóa đệ quy), chỉ xóa thư mục đủ cũ.
    let mut dirs: Vec<PathBuf> = dirs_to_prune.into_iter().collect();
    dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    for dir in dirs {
        // Kiểm tra lại reparse point, ranh giới root và mtime chụp trước khi gọi `remove_dir`.
        if let Ok(meta) = fs::symlink_metadata(&dir)
            && meta.is_dir()
            && !is_reparse_point(&meta)
            && let Ok(canon_dir) = fs::canonicalize(&dir)
            && is_strictly_within(&canon_dir, &canon_root)
            && old_dirs.contains(&canon_dir)
        {
            let _ = fs::remove_dir(&canon_dir);
        }
    }
    Ok(report)
}

/// Thực thi xóa an toàn các ứng viên trong `target_root` theo `mode`.
pub fn execute(
    candidates: &[Candidate],
    target_root: &Path,
    older_than: Duration,
    mode: DeleteMode,
) -> Result<DeleteReport> {
    execute_with_hook(candidates, target_root, older_than, mode, |_| {})
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs::{self, File, OpenOptions};
    use std::path::{Component, Path, PathBuf};
    #[cfg(windows)]
    use std::process::Command;
    use std::time::{Duration, SystemTime};

    use proptest::prelude::*;
    use tempfile::TempDir;

    use super::{
        DeleteMode, SkipReason, execute, is_forbidden, is_locked_trash, is_strictly_within,
        resolve_forbidden_lists_with,
    };
    use crate::scan::{Candidate, collect_candidates};
    use crate::targets::{Filter, Target};

    #[test]
    fn selected_recycle_checks_size_and_leaves_unselected_files_and_parent_out_of_operation() {
        let directory = TempDir::new().unwrap();
        let root = super::checked_root(directory.path()).unwrap();
        let parent = root.join("within");
        fs::create_dir(&parent).unwrap();
        let selected = parent.join("selected.dat");
        let unchanged = parent.join("leave.dat");
        let resized = parent.join("changed.dat");
        for path in [&selected, &unchanged, &resized] {
            fs::write(path, b"data").unwrap();
        }
        let candidate = |path: &Path| Candidate {
            path: path.to_path_buf(),
            size: 4,
            modified: fs::symlink_metadata(path).unwrap().modified().unwrap(),
        };
        let mut resized_candidate = candidate(&resized);
        resized_candidate.size = 2;
        let selected_candidate = candidate(&selected);
        let mut received = Vec::new();
        let report = super::recycle_selected_with(
            &[&selected_candidate, &resized_candidate],
            &root,
            Duration::ZERO,
            |_| {},
            |path| {
                received.push(path.to_path_buf());
                fs::remove_file(path).unwrap();
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(received, vec![selected]);
        assert_eq!(report.deleted_files, 1);
        assert_eq!(report.skipped[0].path, resized);
        assert!(unchanged.exists() && resized.exists());
        assert!(parent.is_dir());
    }

    #[cfg(windows)]
    #[test]
    fn selected_recycle_refuses_junction_even_if_it_points_inside_the_root() {
        let directory = TempDir::new().unwrap();
        let root = super::checked_root(directory.path()).unwrap();
        let original = root.join("inside");
        fs::create_dir(&original).unwrap();
        let fixture = original.join("sample.dat");
        fs::write(&fixture, b"keep").unwrap();
        let link = root.join("link");
        let output = Command::new("cmd")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(crate::large_files::format_display_path(&link))
            .arg(crate::large_files::format_display_path(&original))
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let candidate = Candidate {
            path: link.join("sample.dat"),
            size: 4,
            modified: fs::symlink_metadata(&fixture).unwrap().modified().unwrap(),
        };
        let report = super::recycle_selected_with(
            &[&candidate],
            &root,
            Duration::ZERO,
            |_| {},
            |_| panic!("không được chuyển file qua junction"),
        )
        .unwrap();
        assert_eq!(report.skipped[0].reason, SkipReason::ReparsePoint);
        assert_eq!(fs::read(&fixture).unwrap(), b"keep");
    }

    fn make_target(root: PathBuf) -> Target {
        Target {
            id: "test".to_string(),
            name: "Test".to_string(),
            root,
            filter: Filter::All,
            recursive: true,
            min_age_days: 0,
        }
    }

    fn set_mtime(path: &Path, time: SystemTime) {
        let file = OpenOptions::new()
            .write(true)
            .open(path)
            .expect("mở file để chỉnh mtime");
        file.set_modified(time).expect("đặt mtime");
    }

    fn snapshot_tree(root: &Path) -> BTreeMap<PathBuf, (u64, SystemTime)> {
        let mut map = BTreeMap::new();
        for entry in walkdir::WalkDir::new(root).follow_links(false) {
            let entry = entry.expect("đọc entry khi chụp snapshot");
            if entry.depth() == 0 {
                continue;
            }
            let meta = fs::symlink_metadata(entry.path()).expect("đọc metadata");
            if meta.is_file() {
                let rel = entry
                    .path()
                    .strip_prefix(root)
                    .expect("strip_prefix")
                    .to_path_buf();
                map.insert(rel, (meta.len(), meta.modified().expect("đọc mtime")));
            }
        }
        map
    }

    #[cfg(windows)]
    fn create_junction(link: &Path, target: &Path) {
        let output = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .expect("chạy mklink /J");
        assert!(
            output.status.success(),
            "mklink /J thất bại: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn is_locked_trash_recognizes_sharing_violation_0x80270027() {
        let sharing_err = trash::Error::Os {
            code: 0x8027_0027_u32 as i32,
            description: "the source is in use by another process".to_string(),
        };
        assert_eq!(
            is_locked_trash(&sharing_err),
            SkipReason::LockedOrPermission
        );

        let sharing_dest = trash::Error::Os {
            code: 0x8027_0026_u32 as i32,
            description: "sharing violation".to_string(),
        };
        assert_eq!(
            is_locked_trash(&sharing_dest),
            SkipReason::LockedOrPermission
        );

        let access_denied = trash::Error::Os {
            code: 0x8027_0021_u32 as i32,
            description: "access denied to the source".to_string(),
        };
        assert_eq!(
            is_locked_trash(&access_denied),
            SkipReason::LockedOrPermission
        );

        let too_big = trash::Error::Os {
            code: 0x8027_0037_u32 as i32,
            description: "the item is too large for the Recycle Bin".to_string(),
        };
        assert_eq!(is_locked_trash(&too_big), SkipReason::Other);
    }

    #[test]
    fn dry_run_deletes_nothing() {
        let dir = TempDir::new().expect("tạo tempdir");
        let f1 = dir.path().join("a.tmp");
        let f2 = dir.path().join("sub").join("b.tmp");
        fs::create_dir_all(f2.parent().expect("parent")).expect("tạo sub");
        fs::write(&f1, b"hello").expect("ghi f1");
        fs::write(&f2, b"world").expect("ghi f2");

        let candidates = collect_candidates(&make_target(dir.path().to_path_buf()), Duration::ZERO);
        assert_eq!(candidates.len(), 2);

        let report = execute(&candidates, dir.path(), Duration::ZERO, DeleteMode::DryRun)
            .expect("dry run thành công");
        assert_eq!(report.deleted_files, 0);
        assert!(f1.exists());
        assert!(f2.exists());
    }

    #[test]
    fn older_than_deletes_old_and_keeps_new() {
        let dir = TempDir::new().expect("tạo tempdir");
        let old_file = dir.path().join("old.tmp");
        let new_file = dir.path().join("new.tmp");
        fs::write(&old_file, b"old data").expect("ghi old");
        fs::write(&new_file, b"new data").expect("ghi new");

        let two_days_ago = SystemTime::now() - Duration::from_secs(2 * 86_400);
        set_mtime(&old_file, two_days_ago);

        let one_day = Duration::from_secs(86_400);
        let candidates = collect_candidates(&make_target(dir.path().to_path_buf()), one_day);
        assert_eq!(candidates.len(), 1);

        let report = execute(&candidates, dir.path(), one_day, DeleteMode::Permanent)
            .expect("execute thành công");
        assert_eq!(report.deleted_files, 1);
        assert!(!old_file.exists());
        assert!(new_file.exists());
    }

    #[cfg(windows)]
    #[test]
    fn junction_inside_root_preserves_external_files() {
        let root = TempDir::new().expect("tạo root");
        let outside = TempDir::new().expect("tạo outside");
        let inside_file = root.path().join("local.tmp");
        let outside_file = outside.path().join("keep.txt");
        fs::write(&inside_file, b"local").expect("ghi inside");
        fs::write(&outside_file, b"important").expect("ghi outside");

        let junction = root.path().join("junc");
        create_junction(&junction, outside.path());

        let candidates =
            collect_candidates(&make_target(root.path().to_path_buf()), Duration::ZERO);
        let report = execute(
            &candidates,
            root.path(),
            Duration::ZERO,
            DeleteMode::Permanent,
        )
        .expect("execute thành công");

        assert_eq!(report.deleted_files, 1);
        assert!(!inside_file.exists());
        assert!(
            outside_file.exists(),
            "file ngoài root qua junction phải còn nguyên"
        );
    }

    #[test]
    fn manual_candidate_outside_root_is_skipped() {
        let root = TempDir::new().expect("tạo root");
        let outside = TempDir::new().expect("tạo outside");
        let outside_file = outside.path().join("secret.txt");
        fs::write(&outside_file, b"do not touch").expect("ghi outside");

        let manual = vec![Candidate {
            path: outside_file.clone(),
            size: 12,
            modified: SystemTime::now() - Duration::from_secs(3600),
        }];
        let report = execute(&manual, root.path(), Duration::ZERO, DeleteMode::Permanent)
            .expect("execute không lỗi cấp root");

        assert_eq!(report.deleted_files, 0);
        assert_eq!(report.skipped.len(), 1);
        assert_eq!(report.skipped[0].reason, SkipReason::OutsideRoot);
        assert!(outside_file.exists());
    }

    #[cfg(windows)]
    #[test]
    fn subdir_replaced_with_junction_after_plan_preserves_external_files() {
        let root = TempDir::new().expect("tạo root");
        let outside = TempDir::new().expect("tạo outside");

        let sub = root.path().join("sub");
        fs::create_dir_all(&sub).expect("tạo sub");
        let planned_file = sub.join("target.txt");
        fs::write(&planned_file, b"temp").expect("ghi file trong sub");

        let outside_file = outside.path().join("target.txt");
        fs::write(&outside_file, b"precious").expect("ghi file trùng tên ngoài root");

        let candidates =
            collect_candidates(&make_target(root.path().to_path_buf()), Duration::ZERO);
        assert_eq!(candidates.len(), 1);

        // Mô phỏng kẻ tấn công thay `sub` bằng junction trỏ ra `outside` sau khi lập kế hoạch.
        fs::remove_file(&planned_file).expect("xóa file mẫu trong sub");
        fs::remove_dir(&sub).expect("xóa thư mục sub");
        create_junction(&sub, outside.path());

        let report = execute(
            &candidates,
            root.path(),
            Duration::ZERO,
            DeleteMode::Permanent,
        )
        .expect("execute hoàn tất");

        assert_eq!(report.deleted_files, 0);
        assert_eq!(report.skipped.len(), 1);
        assert_eq!(report.skipped[0].reason, SkipReason::OutsideRoot);
        assert!(outside_file.exists(), "file ngoài root phải còn nguyên");
    }

    #[test]
    fn forbidden_root_is_rejected() {
        // CHỈ gọi hàm kiểm tra danh sách cấm, KHÔNG gọi execute lên thư mục thật.
        let (exact, trees) = resolve_forbidden_lists_with(|k| {
            std::env::var_os(k)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        });

        if let Some(profile) = std::env::var_os("USERPROFILE")
            && let Ok(canon_profile) = fs::canonicalize(profile)
        {
            assert!(is_forbidden(&canon_profile, &exact, &trees));
        }
        if let Some(local_app) = std::env::var_os("LOCALAPPDATA")
            && let Ok(canon_local) = fs::canonicalize(&local_app)
        {
            assert!(is_forbidden(&canon_local, &exact, &trees));
            let crash_dumps = canon_local.join("CrashDumps");
            assert!(
                !is_forbidden(&crash_dumps, &exact, &trees),
                "thư mục con %LOCALAPPDATA%\\CrashDumps phải được phép"
            );
        }
        // Gốc ổ đĩa bất kỳ luôn bị cấm
        assert!(is_forbidden(Path::new(r"\\?\C:\"), &exact, &trees));
        assert!(is_forbidden(Path::new(r"\\?\D:\"), &exact, &trees));
    }

    #[test]
    fn onedrive_tree_is_forbidden_ce10() {
        let fake_onedrive = TempDir::new().expect("tạo tempdir đóng vai OneDrive");
        let docs_sub = fake_onedrive.path().join("Documents").join("Work");
        fs::create_dir_all(&docs_sub).expect("tạo thư mục con trong OneDrive giả");

        let (exact, trees) = resolve_forbidden_lists_with(|key| match key {
            "OneDrive" => Some(fake_onedrive.path().to_path_buf()),
            _ => None,
        });

        let canon_onedrive = fs::canonicalize(fake_onedrive.path()).expect("canonicalize OneDrive");
        let canon_sub = fs::canonicalize(&docs_sub).expect("canonicalize subdir");

        assert!(is_forbidden(&canon_onedrive, &exact, &trees));
        assert!(is_forbidden(&canon_sub, &exact, &trees));
    }

    #[test]
    fn forbidden_ancestors_are_rejected_ce11() {
        // CHỈ gọi hàm kiểm tra danh sách cấm, KHÔNG gọi execute lên thư mục thật.
        let (exact, trees) = resolve_forbidden_lists_with(|k| {
            std::env::var_os(k)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        });

        if let Some(profile) = std::env::var_os("USERPROFILE")
            && let Ok(canon_profile) = fs::canonicalize(profile)
        {
            // %USERPROFILE%\AppData là cha của %LOCALAPPDATA%/%APPDATA% → phải bị chặn
            let appdata_parent = canon_profile.join("AppData");
            assert!(
                is_forbidden(&appdata_parent, &exact, &trees),
                "%USERPROFILE%\\AppData phải bị chặn vì là cha của %LOCALAPPDATA%"
            );
            // C:\Users là cha của %USERPROFILE% → phải bị chặn
            if let Some(users_dir) = canon_profile.parent() {
                assert!(
                    is_forbidden(users_dir, &exact, &trees),
                    "C:\\Users phải bị chặn vì là cha của %USERPROFILE%"
                );
            }
        }
        if let Some(local_app) = std::env::var_os("LOCALAPPDATA")
            && let Ok(canon_local) = fs::canonicalize(local_app)
        {
            assert!(
                !is_forbidden(&canon_local.join("CrashDumps"), &exact, &trees),
                "%LOCALAPPDATA%\\CrashDumps vẫn phải được phép"
            );
            assert!(
                !is_forbidden(&canon_local.join("Temp"), &exact, &trees),
                "%LOCALAPPDATA%\\Temp vẫn phải được phép"
            );
        }

        // Thư mục cha của %OneDrive% giả cũng phải bị chặn
        let outer = TempDir::new().expect("tạo outer");
        let fake_onedrive = outer.path().join("OneDrive");
        fs::create_dir_all(&fake_onedrive).expect("tạo OneDrive giả");
        let (od_exact, od_trees) = resolve_forbidden_lists_with(|key| match key {
            "OneDrive" => Some(fake_onedrive.clone()),
            _ => None,
        });
        let canon_outer = fs::canonicalize(outer.path()).expect("canonicalize outer");
        assert!(
            is_forbidden(&canon_outer, &od_exact, &od_trees),
            "thư mục cha của %OneDrive% phải bị chặn"
        );
    }

    #[test]
    fn empty_dirs_removed_non_empty_and_root_preserved() {
        let root = TempDir::new().expect("tạo root");
        let empty_nested = root.path().join("a").join("b");
        let non_empty = root.path().join("keep_dir");
        fs::create_dir_all(&empty_nested).expect("tạo a/b");
        fs::create_dir_all(&non_empty).expect("tạo keep_dir");

        let f_del1 = empty_nested.join("old1.tmp");
        let f_del2 = non_empty.join("old2.tmp");
        let f_keep = non_empty.join("keep.tmp");
        fs::write(&f_del1, b"1").expect("ghi f_del1");
        fs::write(&f_del2, b"2").expect("ghi f_del2");
        fs::write(&f_keep, b"3").expect("ghi f_keep");
        // Đánh dấu f_keep có mtime ở tương lai để giữ lại ngay cả với ngưỡng 0 ngày.
        set_mtime(&f_keep, SystemTime::now() + Duration::from_secs(3600));

        let candidates =
            collect_candidates(&make_target(root.path().to_path_buf()), Duration::ZERO);
        let report = execute(
            &candidates,
            root.path(),
            Duration::ZERO,
            DeleteMode::Permanent,
        )
        .expect("execute thành công");

        assert_eq!(report.deleted_files, 2);
        assert!(!empty_nested.exists());
        assert!(!root.path().join("a").exists());
        assert!(non_empty.exists());
        assert!(f_keep.exists());
        assert!(root.path().exists(), "target_root phải luôn tồn tại");
    }

    #[test]
    fn fresh_empty_dir_is_preserved_when_older_than_is_set() {
        let root = TempDir::new().expect("tạo root");
        let fresh_dir = root.path().join("just_created_by_app");
        fs::create_dir_all(&fresh_dir).expect("tạo thư mục vừa sinh");

        let old_file = fresh_dir.join("extracted_old.tmp");
        fs::write(&old_file, b"old content").expect("ghi file");
        set_mtime(
            &old_file,
            SystemTime::now() - Duration::from_secs(2 * 86_400),
        );

        let one_day = Duration::from_secs(86_400);
        let candidates = collect_candidates(&make_target(root.path().to_path_buf()), one_day);
        let report = execute(&candidates, root.path(), one_day, DeleteMode::Permanent)
            .expect("execute thành công");

        assert_eq!(report.deleted_files, 1);
        assert!(!old_file.exists());
        assert!(
            fresh_dir.exists(),
            "thư mục mới tạo chưa đủ ngưỡng tuổi phải được giữ lại"
        );
    }

    #[cfg(windows)]
    #[test]
    fn locked_file_is_skipped_others_deleted() {
        use std::os::windows::fs::OpenOptionsExt;

        let root = TempDir::new().expect("tạo root");
        let locked_path = root.path().join("locked.tmp");
        let free_path = root.path().join("free.tmp");
        fs::write(&locked_path, b"in use").expect("ghi locked");
        fs::write(&free_path, b"can delete").expect("ghi free");

        // Giữ handle độc quyền (share_mode = 0) để mô phỏng file đang bị ứng dụng khác khóa.
        let _guard: File = OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&locked_path)
            .expect("khóa file");

        let candidates =
            collect_candidates(&make_target(root.path().to_path_buf()), Duration::ZERO);
        assert_eq!(candidates.len(), 2);

        let report = execute(
            &candidates,
            root.path(),
            Duration::ZERO,
            DeleteMode::Permanent,
        )
        .expect("execute vẫn hoàn tất khi có file bị khóa");

        assert_eq!(report.deleted_files, 1);
        assert!(!free_path.exists());
        assert!(locked_path.exists());
        assert_eq!(report.skipped.len(), 1);
        assert_eq!(report.skipped[0].reason, SkipReason::LockedOrPermission);
    }

    #[test]
    #[ignore = "chạy tay trong VM để kiểm chứng Recycle Bin thật"]
    fn recycle_bin_deletes_file_manual() {
        let root = TempDir::new().expect("tạo root");
        let f = root.path().join("to_recycle.tmp");
        fs::write(&f, b"recycle me").expect("ghi file");

        let candidates =
            collect_candidates(&make_target(root.path().to_path_buf()), Duration::ZERO);
        let report = execute(
            &candidates,
            root.path(),
            Duration::ZERO,
            DeleteMode::RecycleBin,
        )
        .expect("chuyển vào Recycle Bin thành công");

        assert_eq!(report.deleted_files, 1);
        assert!(!f.exists());
    }

    #[cfg(windows)]
    #[test]
    fn short_8_3_name_in_forbidden_list_rejects_long_root() {
        use std::os::windows::process::CommandExt;

        let dir = TempDir::new().expect("tạo tempdir");
        let long_dir = dir.path().join("averylongdirectoryname_forbidden");
        fs::create_dir_all(&long_dir).expect("tạo thư mục tên dài");

        let raw_cmd = format!(r#"/C for %I in ("{}") do @echo %~sI"#, long_dir.display());
        let output = Command::new("cmd")
            .raw_arg(&raw_cmd)
            .output()
            .expect("lấy tên ngắn 8.3");
        let short_str = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let short_path = PathBuf::from(&short_str);

        if short_path == long_dir || !short_str.contains('~') {
            eprintln!(
                "Ghi chú: ổ đĩa không tạo tên ngắn 8.3 (short={short_str}), bỏ qua kiểm tra CE6."
            );
            return;
        }

        // Canonicalize tên ngắn 8.3 đưa vào danh sách cấm giống như `resolve_forbidden_lists_with`.
        let canon_from_short = fs::canonicalize(&short_path).expect("canonicalize tên ngắn");
        let canon_from_long = fs::canonicalize(&long_dir).expect("canonicalize tên dài");
        assert!(
            is_forbidden(&canon_from_long, &[canon_from_short], &[]),
            "root tên dài phải bị chặn khi tên ngắn 8.3 nằm trong danh sách cấm"
        );
    }

    #[test]
    fn future_mtime_file_is_kept_without_panic() {
        let root = TempDir::new().expect("tạo root");
        let future_file = root.path().join("future.tmp");
        fs::write(&future_file, b"from the future").expect("ghi file");

        let future_time = SystemTime::now() + Duration::from_secs(3600);
        set_mtime(&future_file, future_time);

        // Ngay cả khi older_than = 0, file có mtime tương lai vẫn bị coi là mới và giữ lại (CE8).
        let collected = collect_candidates(&make_target(root.path().to_path_buf()), Duration::ZERO);
        assert!(collected.is_empty());

        let manual = vec![Candidate {
            path: future_file.clone(),
            size: 15,
            modified: future_time,
        }];
        let report = execute(&manual, root.path(), Duration::ZERO, DeleteMode::Permanent)
            .expect("không panic với mtime tương lai");
        assert_eq!(report.deleted_files, 0);
        assert_eq!(report.skipped.len(), 1);
        assert_eq!(report.skipped[0].reason, SkipReason::ModifiedTooRecent);
        assert!(future_file.exists());
    }

    /// Hàm đối chiếu độc lập so từng component theo ASCII không phân biệt hoa/thường.
    fn reference_strictly_within(path: &Path, root: &Path) -> bool {
        let p_comps: Vec<Component<'_>> = path.components().collect();
        let r_comps: Vec<Component<'_>> = root.components().collect();
        if p_comps.len() <= r_comps.len() {
            return false;
        }
        r_comps.iter().zip(p_comps.iter()).all(|(rc, pc)| {
            rc.as_os_str()
                .to_string_lossy()
                .eq_ignore_ascii_case(&pc.as_os_str().to_string_lossy())
        })
    }

    fn component_strategy() -> impl Strategy<Value = &'static str> {
        prop_oneof![
            Just("Temp"),
            Just("Temp2"),
            Just("TEMP"),
            Just("temp"),
            Just("a"),
            Just("b"),
            Just("sub"),
            Just("file.txt"),
        ]
    }

    fn build_canonical_path(segs: &[&str]) -> PathBuf {
        let mut p = PathBuf::from(r"\\?\C:\");
        for s in segs {
            p.push(s);
        }
        p
    }

    proptest! {
        #[test]
        fn prop_is_strictly_within_matches_reference(
            root_segs in prop::collection::vec(component_strategy(), 1..=4),
            path_segs in prop::collection::vec(component_strategy(), 1..=6),
        ) {
            let root = build_canonical_path(&root_segs);
            let path = build_canonical_path(&path_segs);

            // path == root luôn là false
            prop_assert!(!is_strictly_within(&root, &root));
            // CE4: C:\a\Temp và C:\a\Temp2\x không khớp
            prop_assert!(!is_strictly_within(
                Path::new(r"\\?\C:\a\Temp2\x"),
                Path::new(r"\\?\C:\a\Temp")
            ));

            prop_assert_eq!(
                is_strictly_within(&path, &root),
                reference_strictly_within(&path, &root)
            );
        }

        #[test]
        fn prop_is_forbidden_rejects_ancestors_and_tree_descendants(
            exact_specs in prop::collection::vec(prop::collection::vec(component_strategy(), 1..=4), 0..=4),
            tree_specs in prop::collection::vec(prop::collection::vec(component_strategy(), 1..=4), 0..=4),
            extra_segs in prop::collection::vec(component_strategy(), 1..=3),
        ) {
            let exact: Vec<PathBuf> = exact_specs.iter().map(|s| build_canonical_path(s)).collect();
            let trees: Vec<PathBuf> = tree_specs.iter().map(|s| build_canonical_path(s)).collect();

            // Mọi mục cấm và mọi tổ tiên của nó đều phải bị từ chối (CE11).
            for f in exact.iter().chain(trees.iter()) {
                prop_assert!(is_forbidden(f, &exact, &trees));
                let mut cur = f.parent();
                while let Some(ancestor) = cur {
                    prop_assert!(is_forbidden(ancestor, &exact, &trees));
                    cur = ancestor.parent();
                }
            }

            // Mọi thư mục con nằm trong cây cấm đều phải bị từ chối.
            for t in &trees {
                let mut desc = t.clone();
                for seg in &extra_segs {
                    desc.push(seg);
                }
                prop_assert!(is_forbidden(&desc, &exact, &trees));
            }
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(32))]

        #[test]
        fn prop_dry_run_does_not_modify_filesystem(
            file_specs in prop::collection::vec(
                (prop::collection::vec(0usize..3, 0..=3), 0usize..=512),
                0..=30
            )
        ) {
            let dir = TempDir::new().expect("tạo tempdir");
            for (idx, (segs, size)) in file_specs.into_iter().enumerate() {
                let mut parent = dir.path().to_path_buf();
                for seg in segs {
                    parent.push(format!("d{seg}"));
                }
                fs::create_dir_all(&parent).expect("tạo thư mục ngẫu nhiên");
                fs::write(parent.join(format!("f_{idx}.tmp")), vec![b'x'; size]).expect("ghi file");
            }

            let before = snapshot_tree(dir.path());
            let candidates = collect_candidates(&make_target(dir.path().to_path_buf()), Duration::ZERO);
            let report = execute(&candidates, dir.path(), Duration::ZERO, DeleteMode::DryRun)
                .expect("dry run thành công");
            let after = snapshot_tree(dir.path());

            prop_assert_eq!(report.deleted_files, 0);
            prop_assert_eq!(before, after);
        }
    }
}
