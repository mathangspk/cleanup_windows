use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use walkdir::WalkDir;

use crate::targets::Target;

#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanStatus {
    Ok,
    NotFound,
}

#[derive(Debug)]
pub struct ScanResult {
    pub files: u64,
    pub bytes: u64,
    pub errors: Vec<(PathBuf, String)>,
    pub status: ScanStatus,
}

/// Một file đủ điều kiện được đưa vào kế hoạch dọn dẹp (thu thập chỉ đọc).
#[derive(Debug, Clone)]
pub struct Candidate {
    pub path: PathBuf,
    pub size: u64,
    pub modified: SystemTime,
}

/// Kiểm tra file đã đủ cũ so với ngưỡng `older_than` hay chưa.
/// Nếu mtime nằm ở tương lai hoặc trước 1970 (`duration_since` trả `Err`) thì coi là file MỚI
/// và giữ lại để tránh panic hoặc xóa nhầm (CE8).
pub(crate) fn is_old_enough(modified: SystemTime, now: SystemTime, older_than: Duration) -> bool {
    if modified.duration_since(UNIX_EPOCH).is_err() {
        return false;
    }
    match now.duration_since(modified) {
        Ok(age) => age >= older_than,
        Err(_) => false,
    }
}

/// Trích thông điệp lỗi ngắn gọn từ `walkdir::Error`, tránh lặp đường dẫn hai lần.
fn format_walkdir_error(err: &walkdir::Error) -> String {
    err.io_error()
        .map(|io_err| io_err.to_string())
        .unwrap_or_else(|| err.to_string())
}

/// Kiểm tra metadata có phải symlink hoặc Windows reparse point (bao gồm junction) hay không.
fn is_reparse_or_symlink(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }

    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return true;
        }
    }

    false
}

/// Quét chỉ đọc một mục tiêu, đếm số file và tổng dung lượng theo bộ lọc.
/// Không đi theo symlink/junction, không mở nội dung file, gặp lỗi thì ghi nhận và đi tiếp.
pub fn scan_target(target: &Target) -> ScanResult {
    let root_meta = match fs::symlink_metadata(&target.root) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return ScanResult {
                files: 0,
                bytes: 0,
                errors: Vec::new(),
                status: ScanStatus::NotFound,
            };
        }
        Err(err) => {
            return ScanResult {
                files: 0,
                bytes: 0,
                errors: vec![(target.root.clone(), err.to_string())],
                status: ScanStatus::Ok,
            };
        }
    };

    if is_reparse_or_symlink(&root_meta) {
        return ScanResult {
            files: 0,
            bytes: 0,
            errors: vec![(
                target.root.clone(),
                "Bỏ qua thư mục gốc vì là symlink hoặc junction".to_string(),
            )],
            status: ScanStatus::Ok,
        };
    }

    if !root_meta.is_dir() {
        return ScanResult {
            files: 0,
            bytes: 0,
            errors: vec![(
                target.root.clone(),
                "Đường dẫn gốc không phải là thư mục".to_string(),
            )],
            status: ScanStatus::Ok,
        };
    }

    let mut walker = WalkDir::new(&target.root).follow_links(false);
    if !target.recursive {
        walker = walker.max_depth(1);
    }

    let mut files: u64 = 0;
    let mut bytes: u64 = 0;
    let mut errors: Vec<(PathBuf, String)> = Vec::new();

    let mut iter = walker.into_iter();
    while let Some(entry_result) = iter.next() {
        let entry = match entry_result {
            Ok(entry) => entry,
            Err(err) => {
                let path = err
                    .path()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| target.root.clone());
                errors.push((path, format_walkdir_error(&err)));
                continue;
            }
        };

        if entry.depth() == 0 {
            continue;
        }

        let path = entry.path();
        let meta = match fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(err) => {
                errors.push((path.to_path_buf(), err.to_string()));
                if entry.file_type().is_dir() {
                    iter.skip_current_dir();
                }
                continue;
            }
        };

        if is_reparse_or_symlink(&meta) {
            // Chỉ gọi skip_current_dir khi walkdir coi entry là thư mục và đã đẩy nó vào stack.
            if entry.file_type().is_dir() {
                iter.skip_current_dir();
            }
            continue;
        }

        if !meta.is_file() {
            continue;
        }

        let file_name = entry.file_name().to_string_lossy();
        if target.filter.matches(&file_name) {
            files += 1;
            bytes = bytes.saturating_add(meta.len());
        }
    }

    ScanResult {
        files,
        bytes,
        errors,
        status: ScanStatus::Ok,
    }
}

/// Thu thập danh sách file ứng viên đủ tuổi (chỉ đọc), dùng lại logic bỏ qua symlink/junction của `scan_target`.
pub fn collect_candidates(target: &Target, older_than: Duration) -> Vec<Candidate> {
    if !matches!(
        fs::symlink_metadata(&target.root),
        Ok(meta) if !is_reparse_or_symlink(&meta) && meta.is_dir()
    ) {
        return Vec::new();
    }

    let mut walker = WalkDir::new(&target.root).follow_links(false);
    if !target.recursive {
        walker = walker.max_depth(1);
    }

    let now = SystemTime::now();
    let mut candidates = Vec::new();
    let mut iter = walker.into_iter();

    while let Some(entry_result) = iter.next() {
        let Ok(entry) = entry_result else {
            continue;
        };

        if entry.depth() == 0 {
            continue;
        }

        let path = entry.path();
        let meta = match fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(_) => {
                if entry.file_type().is_dir() {
                    iter.skip_current_dir();
                }
                continue;
            }
        };

        if is_reparse_or_symlink(&meta) {
            if entry.file_type().is_dir() {
                iter.skip_current_dir();
            }
            continue;
        }

        if !meta.is_file() {
            continue;
        }

        let file_name = entry.file_name().to_string_lossy();
        if !target.filter.matches(&file_name) {
            continue;
        }

        let Ok(modified) = meta.modified() else {
            continue;
        };

        if is_old_enough(modified, now, older_than) {
            candidates.push(Candidate {
                path: path.to_path_buf(),
                size: meta.len(),
                modified,
            });
        }
    }

    candidates
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    #[cfg(windows)]
    use std::process::Command;

    use proptest::prelude::*;
    use tempfile::TempDir;

    use super::{ScanStatus, scan_target};
    use crate::targets::{Filter, Target};

    fn make_target(root: PathBuf, filter: Filter, recursive: bool) -> Target {
        Target {
            id: "test".to_string(),
            name: "Test".to_string(),
            root,
            filter,
            recursive,
            default_older_than_days: 0,
        }
    }

    #[test]
    fn format_walkdir_error_uses_io_error_without_duplicating_path() {
        let dir = TempDir::new().expect("tạo tempdir");
        let missing = dir.path().join("khong_ton_tai_abc");
        let err = walkdir::WalkDir::new(&missing)
            .into_iter()
            .next()
            .expect("có 1 phần tử")
            .expect_err("phải trả lỗi NotFound");

        let msg = super::format_walkdir_error(&err);
        assert!(
            !msg.contains("khong_ton_tai_abc"),
            "thông điệp lỗi không nên lặp lại đường dẫn: {msg}"
        );
    }

    #[test]
    fn scan_nested_directories() {
        let dir = TempDir::new().expect("tạo tempdir");
        let nested = dir.path().join("level1").join("level2");
        fs::create_dir_all(&nested).expect("tạo thư mục lồng nhau");

        fs::write(dir.path().join("a.txt"), vec![b'a'; 10]).expect("ghi file a");
        fs::write(dir.path().join("level1").join("b.txt"), vec![b'b'; 25]).expect("ghi file b");
        fs::write(nested.join("c.bin"), vec![b'c'; 100]).expect("ghi file c");

        let target = make_target(dir.path().to_path_buf(), Filter::All, true);
        let result = scan_target(&target);

        assert_eq!(result.status, ScanStatus::Ok);
        assert_eq!(result.files, 3);
        assert_eq!(result.bytes, 135);
        assert!(result.errors.is_empty());
    }

    #[test]
    fn scan_nonexistent_directory() {
        let dir = TempDir::new().expect("tạo tempdir");
        let missing = dir.path().join("does_not_exist");

        let target = make_target(missing, Filter::All, true);
        let result = scan_target(&target);

        assert_eq!(result.status, ScanStatus::NotFound);
        assert_eq!(result.files, 0);
        assert_eq!(result.bytes, 0);
        assert!(result.errors.is_empty());
    }

    #[test]
    fn scan_prefix_suffix_non_recursive() {
        let dir = TempDir::new().expect("tạo tempdir");
        let sub = dir.path().join("sub");
        fs::create_dir_all(&sub).expect("tạo thư mục con");

        fs::write(dir.path().join("thumbcache_32.db"), vec![1u8; 40]).expect("ghi file 1");
        fs::write(dir.path().join("THUMBCACHE_256.DB"), vec![2u8; 60]).expect("ghi file 2");
        fs::write(dir.path().join("other.db"), vec![3u8; 80]).expect("ghi file khác");
        fs::write(dir.path().join("thumbcache_noext"), vec![4u8; 90]).expect("ghi file sai đuôi");
        fs::write(sub.join("thumbcache_99.db"), vec![5u8; 120]).expect("ghi file trong subdir");

        let target = make_target(
            dir.path().to_path_buf(),
            Filter::FileNamePrefixSuffix {
                prefix: "thumbcache_".to_string(),
                suffix: ".db".to_string(),
            },
            false,
        );
        let result = scan_target(&target);

        assert_eq!(result.status, ScanStatus::Ok);
        assert_eq!(result.files, 2);
        assert_eq!(result.bytes, 100);
        assert!(result.errors.is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn scan_skips_junction() {
        let dir_a = TempDir::new().expect("tạo tempdir A");
        let dir_b = TempDir::new().expect("tạo tempdir B");

        fs::write(dir_a.path().join("a_before.txt"), vec![b'a'; 15]).expect("ghi file trước");
        fs::write(dir_a.path().join("z_after.txt"), vec![b'z'; 25]).expect("ghi file sau");
        fs::write(dir_b.path().join("outside.bin"), vec![b'x'; 5000]).expect("ghi file ngoài");

        let junction_path = dir_a.path().join("m_junction");
        let output = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&junction_path)
            .arg(dir_b.path())
            .output()
            .expect("chạy lệnh mklink /J");

        assert!(
            output.status.success(),
            "mklink /J thất bại: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        let target = make_target(dir_a.path().to_path_buf(), Filter::All, true);
        let result = scan_target(&target);

        assert_eq!(result.status, ScanStatus::Ok);
        assert_eq!(result.files, 2);
        assert_eq!(result.bytes, 40);
        assert!(result.errors.is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn scan_skips_file_symlink() {
        use std::os::windows::fs::symlink_file;

        let dir_a = TempDir::new().expect("tạo tempdir A");
        let dir_b = TempDir::new().expect("tạo tempdir B");

        let external_file = dir_b.path().join("secret.bin");
        fs::write(&external_file, vec![b's'; 2048]).expect("ghi file ngoài");
        fs::write(dir_a.path().join("local.txt"), vec![b'l'; 12]).expect("ghi file nội bộ");

        let symlink_path = dir_a.path().join("link_to_secret.bin");
        if let Err(err) = symlink_file(&external_file, &symlink_path) {
            eprintln!(
                "Ghi chú: bỏ qua test scan_skips_file_symlink vì không tạo được symlink file (thiếu Developer Mode/admin): {err}"
            );
            return;
        }

        let target = make_target(dir_a.path().to_path_buf(), Filter::All, true);
        let result = scan_target(&target);

        assert_eq!(result.status, ScanStatus::Ok);
        assert_eq!(result.files, 1);
        assert_eq!(result.bytes, 12);
        assert!(result.errors.is_empty());
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(32))]

        #[test]
        fn prop_scan_random_tree_matches_independent_totals(
            file_specs in prop::collection::vec(
                (prop::collection::vec(0usize..3, 0..=4), 0usize..=2048),
                0..=30
            )
        ) {
            let dir = TempDir::new().expect("tạo tempdir");
            let mut expected_files: u64 = 0;
            let mut expected_bytes: u64 = 0;

            for (idx, (dir_segments, size)) in file_specs.into_iter().enumerate() {
                let mut parent = dir.path().to_path_buf();
                for seg in dir_segments {
                    parent.push(format!("d{seg}"));
                }
                fs::create_dir_all(&parent).expect("tạo thư mục con ngẫu nhiên");

                let file_path = parent.join(format!("file_{idx}.bin"));
                fs::write(&file_path, vec![0u8; size]).expect("ghi file ngẫu nhiên");

                expected_files += 1;
                expected_bytes += size as u64;
            }

            let target = make_target(dir.path().to_path_buf(), Filter::All, true);
            let result = scan_target(&target);

            prop_assert_eq!(result.status, ScanStatus::Ok);
            prop_assert!(result.errors.is_empty());
            prop_assert_eq!(result.files, expected_files);
            prop_assert_eq!(result.bytes, expected_bytes);
        }
    }
}
