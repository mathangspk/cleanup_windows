//! Kiểm kê file lớn chỉ đọc trên ổ hệ thống (`cleanup large-files`).
//!
//! Nguyên tắc an toàn:
//! - Chỉ đọc metadata, tuyệt đối không mở nội dung file, không gọi `crate::delete`,
//!   không sửa hay xóa bất kỳ tệp/thư mục nào.
//! - Phạm vi bản đầu chỉ cho phép quét trên ổ hệ thống (`%SystemDrive%`, vd `C:\`).
//! - Chặn I/O ra ngoài ổ hệ thống ngay từ khâu xây dựng bối cảnh biến môi trường
//!   (bỏ qua mốc UNC/ổ khác; không `canonicalize` xuyên reparse/placeholder; vẫn giữ
//!   hỗ trợ chuẩn hóa tên ngắn 8.3 trên phần tổ tiên sạch).
//! - Duyệt cây trực tiếp bằng `std::fs::read_dir` kết hợp stack: mọi kiểm tra loại
//!   đường dẫn, thuộc tính reparse/offline/recall và các root cần bỏ qua (OneDrive,
//!   `$Recycle.Bin`, `System Volume Information`) đều chạy **TRƯỚC** khi gọi `read_dir`
//!   cho thư mục con.
//! - Trên Windows, dùng `std::fs::DirEntry::metadata()` (đọc trực tiếp từ `WIN32_FIND_DATAW`,
//!   không theo symlink/reparse và không phát sinh syscall phụ cho mỗi tệp).
//! - Chỉ báo cáo **kích thước logic** (`Metadata::len()`), không cộng tổng byte
//!   "chắc chắn thu hồi" để tránh cộng trùng hard link hoặc lệch do nén/sparse.

use std::cmp::Ordering;
use std::env;
use std::fs::{self, DirEntry};
use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf, Prefix};
use std::time::{Duration, SystemTime};

use anyhow::{Context, Result, bail};

use crate::scan::{is_old_enough, is_reparse_or_symlink};

/// Chuỗi ngưỡng mặc định cho CLI: 512 MiB (theo đơn vị nhị phân IEC).
pub const DEFAULT_MIN_SIZE_ARG: &str = "512MiB";
/// Số kết quả tối đa giữ lại cho mỗi nhóm mặc định.
pub const DEFAULT_TOP_PER_GROUP: usize = 10;
/// Ngưỡng tuổi tối thiểu (24 giờ) cho ngoại lệ phân loại hẹp trong `%TEMP%`.
const TEMP_MIN_AGE: Duration = Duration::from_secs(24 * 60 * 60);
/// Giới hạn số dòng chi tiết bỏ qua lưu trong bộ nhớ khi bật `--verbose`.
const MAX_SKIPPED_DETAILS: usize = 5_000;

#[cfg(windows)]
const FILE_ATTRIBUTE_OFFLINE: u32 = 0x1000;
#[cfg(windows)]
const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;
#[cfg(windows)]
const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
#[cfg(windows)]
const CLOUD_PLACEHOLDER_MASK: u32 =
    FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;

/// Các tệp hệ thống/khôi phục nằm trực tiếp ở gốc ổ hệ thống.
const SYSTEM_ROOT_FILES: &[&str] = &[
    "pagefile.sys",
    "hiberfil.sys",
    "swapfile.sys",
    "dumpstack.log.tmp",
    "memory.dmp",
];

/// Thư mục hệ thống/khôi phục ở gốc ổ hệ thống (luôn xếp `SystemKeep`).
const SYSTEM_TOP_DIRS: &[&str] = &["recovery", "boot", "windows.old", "perflogs", "windowsapps"];

/// Thành phần tên thư mục thuộc công cụ phát triển / container (xếp `AppManaged`).
const APP_MANAGED_DIR_NAMES: &[&str] = &[
    ".docker",
    ".cargo",
    ".rustup",
    ".gradle",
    ".nuget",
    "node_modules",
    ".venv",
    ".conda",
];

/// Đuôi tệp máy ảo / ảnh đĩa hệ thống (ưu tiên `AppManaged` cao hơn ngoại lệ `%TEMP%`).
const VM_DISK_EXTENSIONS: &[&str] = &[
    "vhdx", "vhd", "vmdk", "vdi", "qcow2", "ova", "ovf", "wim", "esd",
];

/// Đuôi tệp cơ sở dữ liệu (ưu tiên `AppManaged` cao hơn ngoại lệ `%TEMP%`).
const DATABASE_EXTENSIONS: &[&str] = &[
    "mdf", "ldf", "ndf", "sqlite", "sqlite3", "db", "mdb", "accdb", "ibd",
];

/// Đuôi tệp mô hình AI/ML (ưu tiên `AppManaged` cao hơn ngoại lệ `%TEMP%`).
const MODEL_EXTENSIONS: &[&str] = &[
    "gguf",
    "safetensors",
    "ckpt",
    "pt",
    "pth",
    "onnx",
    "mlmodel",
    "tflite",
    "h5",
];

/// Đuôi tệp kho thư điện tử do ứng dụng quản lý (ưu tiên `AppManaged` cao hơn ngoại lệ `%TEMP%`).
const MAIL_STORE_EXTENSIONS: &[&str] = &["ost", "pst"];

/// Đuôi bộ cài rời (chỉ gợi ý `ManualReview` khi nằm ở vùng cá nhân như Downloads/Desktop).
const STANDALONE_INSTALLER_EXTENSIONS: &[&str] = &["exe", "msi", "msix", "msixbundle", "appx"];

/// Đuôi tệp nén ngoài vùng bảo vệ/ứng dụng.
const ARCHIVE_EXTENSIONS: &[&str] = &["zip", "7z", "rar", "tar", "gz", "tgz", "zst", "xz", "bz2"];

/// Đuôi tệp video/media lớn ngoài vùng bảo vệ/ứng dụng.
const MEDIA_EXTENSIONS: &[&str] = &[
    "mp4", "mkv", "mov", "avi", "wmv", "webm", "flv", "m4v", "ts", "wav", "flac",
];

/// Bốn nhóm phân loại theo mức độ bảo vệ giảm dần.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum LargeFileCategory {
    SystemKeep,
    AppManaged,
    ManualReview,
    Unknown,
}

impl LargeFileCategory {
    pub const ALL: [LargeFileCategory; 4] = [
        LargeFileCategory::SystemKeep,
        LargeFileCategory::AppManaged,
        LargeFileCategory::ManualReview,
        LargeFileCategory::Unknown,
    ];

    pub fn index(self) -> usize {
        match self {
            LargeFileCategory::SystemKeep => 0,
            LargeFileCategory::AppManaged => 1,
            LargeFileCategory::ManualReview => 2,
            LargeFileCategory::Unknown => 3,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            LargeFileCategory::SystemKeep => "Hệ thống / khôi phục — Nên giữ",
            LargeFileCategory::AppManaged => "Dữ liệu do ứng dụng quản lý",
            LargeFileCategory::ManualReview => {
                "Có thể xem xét thủ công (cần tự kiểm tra, không đảm bảo an toàn để xóa)"
            }
            LargeFileCategory::Unknown => "Chưa rõ — thiếu căn cứ phân loại",
        }
    }
}

/// Một file lớn đạt ngưỡng sau khi phân loại.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LargeFileEntry {
    pub path: PathBuf,
    pub logical_bytes: u64,
    pub category: LargeFileCategory,
    pub reason: &'static str,
}

/// Nhóm kết quả giữ tối đa `top` mục lớn nhất kèm tổng số mục khớp ngưỡng.
#[derive(Debug, Default, Clone)]
pub struct CategoryBucket {
    pub total_matched: u64,
    pub items: Vec<LargeFileEntry>,
}

impl CategoryBucket {
    /// Ghi nhận một mục mới: luôn tăng `total_matched` và giữ top-N theo thứ tự ổn định
    /// (`logical_bytes DESC`, hòa thì so `normalize_for_compare(path) ASC`).
    pub fn push(&mut self, entry: LargeFileEntry, limit: usize) {
        self.total_matched += 1;
        if limit == 0 {
            return;
        }

        if self.items.len() == limit
            && let Some(last) = self.items.last()
            && cmp_entries(&entry, last) != Ordering::Less
        {
            return;
        }

        let pos = self
            .items
            .binary_search_by(|existing| cmp_entries(existing, &entry))
            .unwrap_or_else(|idx| idx);

        if pos < limit {
            self.items.insert(pos, entry);
            if self.items.len() > limit {
                self.items.truncate(limit);
            }
        }
    }
}

/// Thống kê quá trình duyệt cây thư mục.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct LargeFilesStats {
    pub scanned_entries: u64,
    pub access_denied_count: u64,
    pub other_error_count: u64,
    pub skipped_reparse_count: u64,
    pub skipped_placeholder_count: u64,
    pub skipped_onedrive_count: u64,
    pub skipped_recycle_bin_count: u64,
    pub skipped_sys_vol_info_count: u64,
    pub skipped_details_truncated: u64,
}

/// Kết quả kiểm kê file lớn hoàn chỉnh cho tầng hiển thị.
#[derive(Debug)]
pub struct LargeFilesReport {
    pub system_drive: char,
    pub root: PathBuf,
    pub min_size_bytes: u64,
    pub top_per_group: usize,
    pub buckets: [CategoryBucket; 4],
    pub stats: LargeFilesStats,
    pub skipped_details: Vec<(PathBuf, String)>,
}

/// Tùy chọn quét đầu vào.
#[derive(Debug, Clone)]
pub struct LargeFilesOptions {
    pub path: Option<PathBuf>,
    pub min_size_bytes: u64,
    pub top_per_group: usize,
    pub collect_skipped_details: bool,
}

/// Bối cảnh đường dẫn đã chuẩn hóa để phân loại và lọc bỏ vùng đặc biệt.
#[derive(Debug, Clone)]
pub struct ClassificationContext {
    pub system_drive: char,
    pub system_drive_root: PathBuf,
    pub system_root: Option<PathBuf>,
    pub windows_installer_dir: Option<PathBuf>,
    pub windows_winsxs_dir: Option<PathBuf>,
    pub system_extra_trees: Vec<PathBuf>,
    pub app_managed_trees: Vec<PathBuf>,
    pub personal_drop_dirs: Vec<PathBuf>,
    pub onedrive_trees: Vec<PathBuf>,
    pub recycle_bin_dir: PathBuf,
    pub sys_vol_info_dir: PathBuf,
    /// Chỉ khác `None` khi `%TEMP%` tồn tại, trên ổ hệ thống, không qua reparse/placeholder,
    /// và không vi phạm vùng bảo vệ/tổ tiên cấm.
    pub validated_temp_dir: Option<PathBuf>,
}

/// Kết quả kiểm tra từng thành phần đường dẫn trước khi `canonicalize` hoặc mở bằng `read_dir`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SafePathWalk {
    /// Toàn bộ đường dẫn tồn tại là thư mục thường sạch (không reparse, không offline/recall).
    CleanDir,
    /// Toàn bộ tổ tiên sạch, nhưng thành phần cuối không phải thư mục.
    CleanNotDir,
    /// Dừng tại thành phần không tồn tại; lưu tổ tiên sạch gần nhất còn tồn tại (nếu có).
    StoppedNotFound {
        last_clean_ancestor: Option<PathBuf>,
    },
    /// Dừng tại thành phần là symlink/junction/reparse point; không đi xuyên qua.
    ReparsePoint {
        component: PathBuf,
        last_clean_ancestor: Option<PathBuf>,
    },
    /// Dừng tại thành phần mang thuộc tính offline/recall (cloud placeholder); không mở.
    CloudPlaceholder {
        component: PathBuf,
        last_clean_ancestor: Option<PathBuf>,
    },
    /// Lỗi đọc metadata khác NotFound (fail-closed).
    MetadataError {
        component: PathBuf,
        error: String,
        last_clean_ancestor: Option<PathBuf>,
    },
}

/// Chuẩn hóa đường dẫn sang dạng chữ thường ASCII (an toàn UTF-16 trên Windows, tránh CE3)
/// và loại bỏ tiền tố `\\?\` ở dạng `VerbatimDisk` để so sánh nhất quán giữa các nguồn.
pub(crate) fn normalize_for_compare(path: &Path) -> PathBuf {
    let stripped = strip_verbatim_disk_prefix(path);
    ascii_lower_path(&stripped)
}

/// Bỏ tiền tố `\\?\` khi đường dẫn ở dạng `\\?\C:\...` để hiển thị gọn cho người dùng.
pub fn format_display_path(path: &Path) -> PathBuf {
    strip_verbatim_disk_prefix(path)
}

fn strip_verbatim_disk_prefix(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let mut comps = path.components();
        if let Some(Component::Prefix(prefix)) = comps.next()
            && let Prefix::VerbatimDisk(drive) = prefix.kind()
        {
            let mut out = PathBuf::from(format!("{}:", (drive as char).to_ascii_uppercase()));
            for comp in comps {
                out.push(comp.as_os_str());
            }
            return out;
        }
    }
    path.to_path_buf()
}

fn ascii_lower_path(path: &Path) -> PathBuf {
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
    {
        PathBuf::from(path.to_string_lossy().to_ascii_lowercase())
    }
}

fn is_equal_or_within_norm(norm_path: &Path, norm_root: &Path) -> bool {
    norm_path == norm_root || norm_path.starts_with(norm_root)
}

fn is_strictly_within_norm(norm_path: &Path, norm_root: &Path) -> bool {
    norm_path != norm_root && norm_path.starts_with(norm_root)
}

fn cmp_entries(a: &LargeFileEntry, b: &LargeFileEntry) -> Ordering {
    b.logical_bytes
        .cmp(&a.logical_bytes)
        .then_with(|| normalize_for_compare(&a.path).cmp(&normalize_for_compare(&b.path)))
}

/// Parse ngưỡng dung lượng cho `--min-size` (vd `512MiB`, `1GiB`, `500MB`, `1048576`).
/// Từ chối `0`, số âm, đơn vị không hợp lệ hoặc tràn `u64`.
pub fn parse_size_bytes(raw: &str) -> Result<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("Ngưỡng kích thước không được để trống");
    }

    let split_idx = trimmed
        .bytes()
        .position(|b| !b.is_ascii_digit())
        .unwrap_or(trimmed.len());

    let num_str = &trimmed[..split_idx];
    let unit_str = trimmed[split_idx..].trim();

    if num_str.is_empty() {
        bail!("Ngưỡng kích thước không hợp lệ '{raw}' (vd: 512MiB, 1GiB, 500MB)");
    }

    let value: u64 = num_str
        .parse()
        .with_context(|| format!("Số kích thước không hợp lệ '{raw}'"))?;

    let multiplier: u64 = match unit_str.to_ascii_lowercase().as_str() {
        "" | "b" => 1,
        "kib" => 1024,
        "mib" => 1024 * 1024,
        "gib" => 1024 * 1024 * 1024,
        "tib" => 1024_u64.pow(4),
        "kb" => 1_000,
        "mb" => 1_000_000,
        "gb" => 1_000_000_000,
        "tb" => 1_000_000_000_000,
        _ => bail!(
            "Đơn vị kích thước không hỗ trợ '{unit_str}' trong '{raw}' (hỗ trợ: B, KiB, MiB, GiB, TiB, KB, MB, GB, TB)"
        ),
    };

    let bytes = value
        .checked_mul(multiplier)
        .ok_or_else(|| anyhow::anyhow!("Ngưỡng kích thước quá lớn (tràn u64): '{raw}'"))?;

    if bytes == 0 {
        bail!("Ngưỡng kích thước phải lớn hơn 0");
    }

    Ok(bytes)
}

/// Đọc và xác thực chữ cái ổ hệ thống từ biến môi trường `SystemDrive` (vd `"C:"` -> `'C'`).
/// Không tự suy đoán `C:` nếu biến môi trường thiếu hoặc sai định dạng.
pub fn resolve_system_drive_with<F>(get_env: F) -> Result<char>
where
    F: Fn(&str) -> Option<String>,
{
    let raw = get_env("SystemDrive").ok_or_else(|| {
        anyhow::anyhow!(
            "Không xác định được ổ hệ thống: biến môi trường SystemDrive không tồn tại hoặc rỗng"
        )
    })?;
    parse_system_drive_value(&raw)
}

fn parse_system_drive_value(raw: &str) -> Result<char> {
    let trimmed = raw.trim();
    let bytes = trimmed.as_bytes();
    let valid = match bytes {
        [letter, b':'] => letter.is_ascii_alphabetic(),
        [letter, b':', b'\\'] | [letter, b':', b'/'] => letter.is_ascii_alphabetic(),
        _ => false,
    };

    if !valid {
        bail!(
            "Giá trị biến môi trường SystemDrive không hợp lệ: '{raw}' (cần dạng chữ cái ổ đĩa như 'C:')"
        );
    }

    Ok((bytes[0] as char).to_ascii_uppercase())
}

/// Trích chữ cái ổ đĩa cục bộ (chỉ chấp nhận đường dẫn tuyệt đối dạng `X:\...` hoặc `\\?\X:\...`).
/// Trả về `Err` cho đường dẫn tương đối, chứa `..`, UNC (`\\server\share`), hoặc device (`\\.\...`).
pub fn extract_absolute_disk_drive(path: &Path) -> Result<char> {
    let raw = path.to_string_lossy();
    if raw.trim().is_empty() {
        bail!("Đường dẫn quét không được để trống");
    }

    if raw.split(['\\', '/']).any(|seg| seg == "..")
        || path.components().any(|c| matches!(c, Component::ParentDir))
    {
        bail!("Từ chối đường dẫn chứa thành phần '..': {}", path.display());
    }

    let mut comps = path.components();
    let first = comps.next();
    let second = comps.next();

    match (first, second) {
        (Some(Component::Prefix(prefix)), Some(Component::RootDir)) => match prefix.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                let ch = (letter as char).to_ascii_uppercase();
                if !ch.is_ascii_alphabetic() {
                    bail!(
                        "Chữ cái ổ đĩa không hợp lệ trong đường dẫn: {}",
                        path.display()
                    );
                }
                Ok(ch)
            }
            Prefix::UNC(_, _) | Prefix::VerbatimUNC(_, _) => {
                bail!(
                    "Từ chối đường dẫn mạng UNC (chỉ hỗ trợ thư mục trên ổ hệ thống): {}",
                    path.display()
                );
            }
            Prefix::DeviceNS(_) | Prefix::Verbatim(_) => {
                bail!(
                    "Từ chối đường dẫn thiết bị/volume đặc biệt (chỉ hỗ trợ thư mục trên ổ hệ thống): {}",
                    path.display()
                );
            }
        },
        _ => bail!(
            "Đường dẫn phải là đường dẫn tuyệt đối trên ổ hệ thống (vd C:\\Users\\...): {}",
            path.display()
        ),
    }
}

/// Kiểm tra thuộc tính tệp Windows cho cloud placeholder (offline / recall-on-open / recall-on-data-access)
/// chỉ từ bitmask `file_attributes` mà không mở tệp.
pub(crate) fn has_cloud_placeholder_attributes(file_attributes: u32) -> bool {
    #[cfg(windows)]
    {
        (file_attributes & CLOUD_PLACEHOLDER_MASK) != 0
    }
    #[cfg(not(windows))]
    {
        let _ = file_attributes;
        false
    }
}

fn is_cloud_placeholder(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        has_cloud_placeholder_attributes(meta.file_attributes())
    }
    #[cfg(not(windows))]
    {
        let _ = meta;
        false
    }
}

/// Đọc metadata không theo symlink từ `DirEntry`:
/// - Trên Windows: `DirEntry::metadata()` lấy trực tiếp từ `WIN32_FIND_DATAW` (không theo symlink/reparse,
///   không gọi thêm syscall phụ cho mỗi file và không mở nội dung file).
/// - Trên nền tảng khác: dùng `fs::symlink_metadata`.
fn dir_entry_metadata_no_follow(entry: &DirEntry) -> io::Result<fs::Metadata> {
    #[cfg(windows)]
    {
        entry.metadata()
    }
    #[cfg(not(windows))]
    {
        fs::symlink_metadata(entry.path())
    }
}

pub(crate) fn is_permission_denied(err: &io::Error) -> bool {
    err.kind() == ErrorKind::PermissionDenied || matches!(err.raw_os_error(), Some(5))
}

/// Duyệt từng thành phần từ gốc xuống bằng `symlink_metadata` TRƯỚC khi `canonicalize` hay `read_dir`:
/// kiểm tra đồng thời reparse point/symlink/junction lẫn thuộc tính offline/recall (cloud placeholder).
fn inspect_path_components_safe(path: &Path) -> SafePathWalk {
    inspect_path_components_with(path, |p| {
        let meta = fs::symlink_metadata(p)?;
        Ok(ComponentMetaSummary {
            is_reparse: is_reparse_or_symlink(&meta),
            is_cloud_placeholder: is_cloud_placeholder(&meta),
            is_dir: meta.is_dir(),
        })
    })
}

#[derive(Debug, Clone, Copy)]
struct ComponentMetaSummary {
    is_reparse: bool,
    is_cloud_placeholder: bool,
    is_dir: bool,
}

fn inspect_path_components_with<F>(path: &Path, read_meta: F) -> SafePathWalk
where
    F: Fn(&Path) -> io::Result<ComponentMetaSummary>,
{
    let components: Vec<Component<'_>> = path.components().collect();
    let mut current = PathBuf::new();
    let mut last_clean_ancestor: Option<PathBuf> = None;

    for (idx, comp) in components.iter().enumerate() {
        let is_last = idx + 1 == components.len();
        match comp {
            Component::Prefix(prefix) => {
                current.push(prefix.as_os_str());
                continue;
            }
            Component::RootDir => {
                current.push(comp.as_os_str());
            }
            Component::CurDir => continue,
            Component::ParentDir => {
                return SafePathWalk::MetadataError {
                    component: path.to_path_buf(),
                    error: "đường dẫn chứa thành phần '..' không hợp lệ".to_string(),
                    last_clean_ancestor,
                };
            }
            Component::Normal(part) => {
                current.push(part);
            }
        }

        match read_meta(&current) {
            Ok(meta) => {
                if meta.is_reparse {
                    return SafePathWalk::ReparsePoint {
                        component: current,
                        last_clean_ancestor,
                    };
                }
                if meta.is_cloud_placeholder {
                    return SafePathWalk::CloudPlaceholder {
                        component: current,
                        last_clean_ancestor,
                    };
                }
                if !is_last && !meta.is_dir {
                    return SafePathWalk::StoppedNotFound {
                        last_clean_ancestor,
                    };
                }
                if meta.is_dir {
                    last_clean_ancestor = Some(current.clone());
                }
                if is_last {
                    return if meta.is_dir {
                        SafePathWalk::CleanDir
                    } else {
                        SafePathWalk::CleanNotDir
                    };
                }
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {
                return SafePathWalk::StoppedNotFound {
                    last_clean_ancestor,
                };
            }
            Err(err) => {
                return SafePathWalk::MetadataError {
                    component: current,
                    error: err.to_string(),
                    last_clean_ancestor,
                };
            }
        }
    }

    SafePathWalk::StoppedNotFound {
        last_clean_ancestor,
    }
}

/// Chuẩn hóa một phần tiền tố sạch (đã xác minh không reparse, không offline/recall) rồi nối phần đuôi
/// mà KHÔNG `canonicalize` xuyên qua reparse point hay thành phần chưa xác minh; giữ hỗ trợ tên ngắn 8.3 (CE6).
fn canonicalize_clean_prefix_only(
    full_path: &Path,
    clean_ancestor: &Path,
    system_drive: char,
) -> Option<PathBuf> {
    let canon_anc = fs::canonicalize(clean_ancestor).ok()?;
    if extract_absolute_disk_drive(&canon_anc).ok()? != system_drive {
        return None;
    }
    let mut out = canon_anc;
    if let Ok(tail) = full_path.strip_prefix(clean_ancestor) {
        for comp in tail.components() {
            if let Component::Normal(part) = comp {
                out.push(part);
            }
        }
    }
    Some(normalize_for_compare(&out))
}

/// Chuẩn hóa mốc đường dẫn lấy từ biến môi trường:
/// - Chặn tuyệt đối I/O ra ngoài ổ hệ thống: bỏ qua ngay (`None`) nếu đường dẫn là UNC, device,
///   tương đối, chứa `..`, hoặc nằm trên ổ đĩa khác `system_drive`.
/// - Chỉ `canonicalize` sau khi kiểm tra từng thành phần sạch (không reparse, không offline/recall).
/// - Nếu thành phần cuối hoặc tổ tiên là reparse/placeholder/chưa tồn tại/lỗi metadata: không vượt qua,
///   vẫn chuẩn hóa phần tổ tiên sạch gần nhất (giữ hỗ trợ alias 8.3 như `TECHNI~1`) hoặc giữ dạng chuỗi đã chuẩn hóa.
fn resolve_env_landmark(raw: &str, system_drive: char, allow_disk_lookup: bool) -> Option<PathBuf> {
    let path = Path::new(raw);
    let drive = extract_absolute_disk_drive(path).ok()?;
    if drive != system_drive {
        return None;
    }

    if !allow_disk_lookup {
        return Some(normalize_for_compare(path));
    }

    match inspect_path_components_safe(path) {
        SafePathWalk::CleanDir | SafePathWalk::CleanNotDir => {
            if let Ok(canon) = fs::canonicalize(path)
                && extract_absolute_disk_drive(&canon).ok() == Some(system_drive)
            {
                return Some(normalize_for_compare(&canon));
            }
            Some(normalize_for_compare(path))
        }
        SafePathWalk::StoppedNotFound {
            last_clean_ancestor,
        }
        | SafePathWalk::ReparsePoint {
            last_clean_ancestor,
            ..
        }
        | SafePathWalk::CloudPlaceholder {
            last_clean_ancestor,
            ..
        }
        | SafePathWalk::MetadataError {
            last_clean_ancestor,
            ..
        } => {
            if let Some(anc) = last_clean_ancestor
                && let Some(resolved) = canonicalize_clean_prefix_only(path, &anc, system_drive)
            {
                return Some(resolved);
            }
            Some(normalize_for_compare(path))
        }
    }
}

fn system_env(name: &str) -> Option<String> {
    env::var(name).ok().filter(|v| !v.is_empty())
}

impl ClassificationContext {
    /// Xây dựng bối cảnh phân loại từ biến môi trường hệ thống.
    /// Không phát sinh I/O lên đường dẫn UNC, ổ ngoài ổ hệ thống hoặc xuyên qua reparse/placeholder.
    pub fn from_system_env() -> Result<Self> {
        Self::from_env_with(system_env, true)
    }

    /// Phiên bản tiêm hàm đọc biến môi trường (phục vụ unit test / tích hợp).
    pub fn from_env_with<F>(get_env: F, allow_disk_lookup: bool) -> Result<Self>
    where
        F: Fn(&str) -> Option<String>,
    {
        let system_drive = resolve_system_drive_with(&get_env)?;
        let drive_root = PathBuf::from(format!("{system_drive}:\\"));
        let norm_drive_root = normalize_for_compare(&drive_root);

        let norm_env_path = |key: &str| -> Option<PathBuf> {
            let val = get_env(key)?;
            resolve_env_landmark(&val, system_drive, allow_disk_lookup)
        };

        let system_root =
            norm_env_path("SystemRoot").or_else(|| Some(norm_drive_root.join("windows")));
        let windows_installer_dir = system_root.as_ref().map(|r| r.join("installer"));
        let windows_winsxs_dir = system_root.as_ref().map(|r| r.join("winsxs"));

        let mut system_extra_trees: Vec<PathBuf> = SYSTEM_TOP_DIRS
            .iter()
            .map(|dir| norm_drive_root.join(dir))
            .collect();

        let mut app_managed_trees = Vec::new();
        for key in [
            "ProgramFiles",
            "ProgramFiles(x86)",
            "ProgramData",
            "APPDATA",
            "LOCALAPPDATA",
        ] {
            if let Some(p) = norm_env_path(key) {
                if key.eq_ignore_ascii_case("ProgramFiles") {
                    system_extra_trees.push(p.join("windowsapps"));
                }
                app_managed_trees.push(p);
            }
        }

        let user_profile = norm_env_path("USERPROFILE");
        let mut personal_drop_dirs = Vec::new();
        if let Some(ref prof) = user_profile {
            app_managed_trees.push(prof.join("appdata").join("locallow"));
            for sub in ["downloads", "desktop"] {
                personal_drop_dirs.push(prof.join(sub));
            }
        }

        let mut onedrive_trees = Vec::new();
        for key in ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"] {
            if let Some(val) = get_env(key)
                && let Some(resolved) = resolve_env_landmark(&val, system_drive, allow_disk_lookup)
            {
                if !onedrive_trees.contains(&resolved) {
                    onedrive_trees.push(resolved);
                }
                // Lưu thêm dạng chuỗi đã chuẩn hóa (trường hợp 8.3 alias) để khớp ngay cả dạng thô trước canonicalize.
                let raw_norm = normalize_for_compare(Path::new(&val));
                if !onedrive_trees.contains(&raw_norm) {
                    onedrive_trees.push(raw_norm);
                }
            }
        }

        let recycle_bin_dir = norm_drive_root.join("$recycle.bin");
        let sys_vol_info_dir = norm_drive_root.join("system volume information");

        let exact_unsafe_for_temp: Vec<PathBuf> = ["USERPROFILE", "APPDATA", "LOCALAPPDATA"]
            .iter()
            .filter_map(|k| norm_env_path(k))
            .collect();

        let mut tree_unsafe_for_temp: Vec<PathBuf> = Vec::new();
        if let Some(ref sr) = system_root {
            tree_unsafe_for_temp.push(sr.clone());
        }
        tree_unsafe_for_temp.extend(system_extra_trees.iter().cloned());
        tree_unsafe_for_temp.extend(onedrive_trees.iter().cloned());
        tree_unsafe_for_temp.push(recycle_bin_dir.clone());
        tree_unsafe_for_temp.push(sys_vol_info_dir.clone());
        for key in ["ProgramFiles", "ProgramFiles(x86)", "ProgramData"] {
            if let Some(p) = norm_env_path(key) {
                tree_unsafe_for_temp.push(p);
            }
        }
        if let Some(ref prof) = user_profile {
            for sub in [
                "documents",
                "desktop",
                "downloads",
                "pictures",
                "videos",
                "music",
            ] {
                tree_unsafe_for_temp.push(prof.join(sub));
            }
        }

        let validated_temp_dir = resolve_validated_temp_dir(
            get_env("TEMP").as_deref(),
            system_drive,
            allow_disk_lookup,
            &exact_unsafe_for_temp,
            &tree_unsafe_for_temp,
        );

        Ok(Self {
            system_drive,
            system_drive_root: norm_drive_root,
            system_root,
            windows_installer_dir,
            windows_winsxs_dir,
            system_extra_trees,
            app_managed_trees,
            personal_drop_dirs,
            onedrive_trees,
            recycle_bin_dir,
            sys_vol_info_dir,
            validated_temp_dir,
        })
    }

    pub fn is_in_onedrive(&self, norm_path: &Path) -> bool {
        self.onedrive_trees
            .iter()
            .any(|od| is_equal_or_within_norm(norm_path, od))
    }

    pub fn is_recycle_bin(&self, norm_path: &Path) -> bool {
        is_equal_or_within_norm(norm_path, &self.recycle_bin_dir)
    }

    pub fn is_sys_vol_info(&self, norm_path: &Path) -> bool {
        is_equal_or_within_norm(norm_path, &self.sys_vol_info_dir)
    }
}

/// Kiểm tra `%TEMP%` có đủ an toàn để bật ngoại lệ phân loại hẹp (fail-closed):
/// phải nằm trên ổ hệ thống, không đi qua reparse point hoặc cloud placeholder,
/// không là gốc ổ đĩa, không nằm trong hoặc là tổ tiên của các thư mục bảo vệ/cá nhân.
fn resolve_validated_temp_dir(
    raw_temp: Option<&str>,
    system_drive: char,
    verify_on_disk: bool,
    exact_unsafe: &[PathBuf],
    tree_unsafe: &[PathBuf],
) -> Option<PathBuf> {
    let raw = raw_temp?;
    let path = Path::new(raw);

    let drive = extract_absolute_disk_drive(path).ok()?;
    if drive != system_drive {
        return None;
    }

    let norm = if verify_on_disk {
        if inspect_path_components_safe(path) != SafePathWalk::CleanDir {
            return None;
        }
        let canon = fs::canonicalize(path).ok()?;
        let canon_drive = extract_absolute_disk_drive(&canon).ok()?;
        if canon_drive != system_drive {
            return None;
        }
        normalize_for_compare(&canon)
    } else {
        normalize_for_compare(path)
    };

    norm.parent()?;

    if exact_unsafe
        .iter()
        .any(|u| norm == *u || is_strictly_within_norm(u, &norm))
    {
        return None;
    }

    if tree_unsafe.iter().any(|u| {
        norm == *u || is_strictly_within_norm(&norm, u) || is_strictly_within_norm(u, &norm)
    }) {
        return None;
    }

    Some(norm)
}

fn check_excluded_root(norm: &Path, display: &Path, ctx: &ClassificationContext) -> Result<()> {
    if ctx.is_in_onedrive(norm) {
        bail!(
            "Từ chối quét trực tiếp vùng OneDrive để tránh đụng cloud placeholder: {}",
            display.display()
        );
    }
    if ctx.is_recycle_bin(norm) {
        bail!(
            "Bỏ qua $Recycle.Bin khi kiểm kê file lớn (không quét trực tiếp): {}",
            display.display()
        );
    }
    if ctx.is_sys_vol_info(norm) {
        bail!(
            "Bỏ qua System Volume Information khi kiểm kê file lớn (vùng khôi phục hệ thống): {}",
            display.display()
        );
    }
    Ok(())
}

/// Xác thực đường dẫn `--path` (hoặc mặc định ổ hệ thống) TRƯỚC khi duyệt:
/// 1. Bắt buộc là đường dẫn tuyệt đối trên chính ổ hệ thống (từ chối ổ khác, UNC, device, tương đối, `..`).
/// 2. Từ chối ngay các root loại trừ (OneDrive, `$Recycle.Bin`, `System Volume Information`) ở dạng thô
///    TRƯỚC khi chạm đĩa / `canonicalize`.
/// 3. Kiểm tra từng thành phần tổ tiên và đích trước `canonicalize` (CE12 + offline/recall):
///    từ chối nếu tổ tiên hoặc đích là reparse point, cloud placeholder (offline/recall), hoặc lỗi metadata.
/// 4. Sau `canonicalize`, kiểm tra lại ổ đĩa và đối chiếu lại các root loại trừ ở dạng canonical
///    (bắt cả trường hợp đường dẫn dùng tên ngắn 8.3).
pub fn validate_scan_root(
    requested_path: Option<&Path>,
    ctx: &ClassificationContext,
) -> Result<PathBuf> {
    let default_root = PathBuf::from(format!("{}:\\", ctx.system_drive));
    let target = requested_path.unwrap_or(&default_root);

    let target_drive = extract_absolute_disk_drive(target)?;
    if target_drive != ctx.system_drive {
        bail!(
            "Bản hiện tại chỉ hỗ trợ quét trên ổ hệ thống ({}:\\); từ chối đường dẫn trên ổ khác ({}:): {}",
            ctx.system_drive,
            target_drive,
            target.display()
        );
    }

    // Từ chối sớm theo dạng thô TRƯỚC khi chạm đĩa hay canonicalize.
    let raw_norm = normalize_for_compare(target);
    check_excluded_root(&raw_norm, &format_display_path(target), ctx)?;

    match inspect_path_components_safe(target) {
        SafePathWalk::CleanDir => {}
        SafePathWalk::CleanNotDir => {
            bail!("Đường dẫn quét không phải là thư mục: {}", target.display());
        }
        SafePathWalk::StoppedNotFound { .. } => {
            bail!("Thư mục quét không tồn tại: {}", target.display());
        }
        SafePathWalk::ReparsePoint { component, .. } => {
            bail!(
                "Từ chối quét vì đường dẫn đi qua symlink/junction/reparse point tại: {}",
                component.display()
            );
        }
        SafePathWalk::CloudPlaceholder { component, .. } => {
            bail!(
                "Từ chối quét vì đường dẫn mang thuộc tính cloud placeholder (offline/recall) tại: {}",
                component.display()
            );
        }
        SafePathWalk::MetadataError {
            component, error, ..
        } => {
            bail!(
                "Không đọc được metadata tại {}: {error}",
                component.display()
            );
        }
    }

    let canon = fs::canonicalize(target)
        .with_context(|| format!("Không thể chuẩn hóa thư mục quét: {}", target.display()))?;

    let canon_drive = extract_absolute_disk_drive(&canon)?;
    if canon_drive != ctx.system_drive {
        bail!(
            "Thư mục sau chuẩn hóa nằm ngoài ổ hệ thống ({}:\\): {}",
            ctx.system_drive,
            format_display_path(&canon).display()
        );
    }

    // Đối chiếu lại theo dạng canonical (bắt cả tên ngắn 8.3 trỏ vào OneDrive / $Recycle.Bin / SVI)
    // TRƯỚC khi gọi `fs::read_dir`.
    let canon_norm = normalize_for_compare(&canon);
    check_excluded_root(&canon_norm, &format_display_path(&canon), ctx)?;

    Ok(canon)
}

fn extension_ascii_lower(path: &Path) -> Option<String> {
    let ext = path.extension()?.to_str()?;
    Some(ext.to_ascii_lowercase())
}

fn file_name_ascii_lower(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    Some(name.to_ascii_lowercase())
}

fn has_app_managed_dir_component(norm_path: &Path) -> bool {
    let Some(parent) = norm_path.parent() else {
        return false;
    };
    parent.components().any(|c| {
        if let Component::Normal(seg) = c {
            let s = seg.to_string_lossy();
            APP_MANAGED_DIR_NAMES.iter().any(|&name| s == name)
        } else {
            false
        }
    })
}

/// Hàm thuần phân loại một tệp theo thứ tự ưu tiên bảo vệ nghiêm ngặt:
/// 1. `SystemKeep`: tệp hệ thống/khôi phục gốc ổ đĩa + vùng `%SystemRoot%` (gồm WinSxS, Windows Installer) + Recovery/Boot/Windows.old.
/// 2. `AppManaged` (dữ liệu quan trọng theo loại tệp): đĩa VM, database, mô hình AI/ML, kho thư Outlook — ưu tiên cao hơn ngoại lệ `%TEMP%`.
/// 3. Ngoại lệ hẹp `%TEMP%`: chỉ file thường nằm trong `%TEMP%` đã xác thực an toàn;
///    - có `modified` xác minh được và `>= 24h` -> `ManualReview` với lý do cụ thể;
///    - mới hơn 24h hoặc không xác minh được tuổi (CE8 / thiếu mtime) -> `Unknown` (không gợi ý dọn).
/// 4. `AppManaged` (theo vùng ứng dụng): `Program Files`, `Program Files (x86)`, `ProgramData`, `AppData`, thư mục công cụ phát triển.
/// 5. `ManualReview`: bộ cài rời trong Downloads/Desktop, ảnh đĩa `.iso`, archive, video/media ngoài vùng bảo vệ/ứng dụng.
/// 6. `Unknown`: mọi tệp còn lại do thiếu căn cứ.
pub fn classify_path(
    path: &Path,
    modified: Option<SystemTime>,
    now: SystemTime,
    ctx: &ClassificationContext,
) -> (LargeFileCategory, &'static str) {
    let norm = normalize_for_compare(path);
    let file_name = file_name_ascii_lower(&norm);
    let ext = extension_ascii_lower(&norm);

    // 1. Hệ thống / khôi phục — ưu tiên cao nhất (chặn mọi video/ZIP/VHDX/MSI nằm trong vùng hệ thống).
    if let (Some(parent), Some(name)) = (norm.parent(), file_name.as_deref())
        && parent == ctx.system_drive_root
        && SYSTEM_ROOT_FILES.contains(&name)
    {
        let reason = match name {
            "pagefile.sys" => "Tệp phân trang (pagefile) của Windows — không tự xóa",
            "hiberfil.sys" => "Tệp ngủ đông (hibernation) của Windows — quản lý qua powercfg",
            "swapfile.sys" => "Tệp swap ứng dụng hiện đại của Windows — không tự xóa",
            _ => "Tệp kết xuất sự cố / khôi phục hệ thống ở gốc ổ đĩa — nên giữ",
        };
        return (LargeFileCategory::SystemKeep, reason);
    }

    if let Some(ref winsxs) = ctx.windows_winsxs_dir
        && is_equal_or_within_norm(&norm, winsxs)
    {
        return (
            LargeFileCategory::SystemKeep,
            "Thuộc Windows\\WinSxS — không tự xóa (chỉ dọn qua DISM)",
        );
    }

    if let Some(ref installer) = ctx.windows_installer_dir
        && is_equal_or_within_norm(&norm, installer)
    {
        return (
            LargeFileCategory::SystemKeep,
            "Thuộc Windows Installer — cần giữ để gỡ cài đặt/cập nhật phần mềm",
        );
    }

    if let Some(ref sys_root) = ctx.system_root
        && is_equal_or_within_norm(&norm, sys_root)
    {
        return (
            LargeFileCategory::SystemKeep,
            "Thuộc thư mục hệ thống Windows — nên giữ",
        );
    }

    if ctx
        .system_extra_trees
        .iter()
        .any(|tree| is_equal_or_within_norm(&norm, tree))
    {
        return (
            LargeFileCategory::SystemKeep,
            "Thuộc vùng khôi phục / khởi động / hệ thống Windows — nên giữ",
        );
    }

    // 2. Dữ liệu quan trọng do ứng dụng quản lý (đĩa VM, database, mô hình AI, kho thư)
    //    có ưu tiên cao hơn ngoại lệ %TEMP% và các vùng cá nhân.
    if let Some(ext_str) = ext.as_deref() {
        if VM_DISK_EXTENSIONS.contains(&ext_str) {
            return (
                LargeFileCategory::AppManaged,
                "Ảnh đĩa máy ảo / container / hệ thống — nên quản lý trong ứng dụng tương ứng",
            );
        }
        if DATABASE_EXTENSIONS.contains(&ext_str) {
            return (
                LargeFileCategory::AppManaged,
                "Tệp cơ sở dữ liệu — nên quản lý qua ứng dụng hoặc hệ quản trị liên quan",
            );
        }
        if MODEL_EXTENSIONS.contains(&ext_str) {
            return (
                LargeFileCategory::AppManaged,
                "Tệp mô hình AI/ML — nên quản lý qua ứng dụng tương ứng",
            );
        }
        if MAIL_STORE_EXTENSIONS.contains(&ext_str) {
            return (
                LargeFileCategory::AppManaged,
                "Kho dữ liệu thư điện tử (.pst/.ost) — quản lý trong ứng dụng thư",
            );
        }
    }

    // 3. Ngoại lệ phân loại hẹp cho %TEMP% mặc định đã xác thực an toàn (chỉ đọc, không tự xóa).
    //    Luôn xử lý dứt điểm tại đây để file Temp mới/không rõ tuổi không rơi xuống ManualReview.
    if let Some(ref temp_dir) = ctx.validated_temp_dir
        && is_strictly_within_norm(&norm, temp_dir)
    {
        let verified_old = modified.is_some_and(|mtime| is_old_enough(mtime, now, TEMP_MIN_AGE));
        if verified_old {
            return (
                LargeFileCategory::ManualReview,
                "Tệp thường trong %TEMP% có lần sửa cuối >= 24 giờ — có thể xem xét thủ công (không đảm bảo tệp đang rảnh)",
            );
        }
        return (
            LargeFileCategory::Unknown,
            "Tệp trong %TEMP% mới sửa (< 24 giờ) hoặc không xác minh được tuổi — chưa gợi ý xem xét dọn",
        );
    }

    // 4. Dữ liệu nằm trong vùng thư mục do ứng dụng quản lý (Program Files, ProgramData, AppData...).
    if ctx
        .app_managed_trees
        .iter()
        .any(|tree| is_equal_or_within_norm(&norm, tree))
    {
        return (
            LargeFileCategory::AppManaged,
            "Nằm trong vùng cài đặt/dữ liệu ứng dụng (Program Files/ProgramData/AppData)",
        );
    }

    if has_app_managed_dir_component(&norm) {
        return (
            LargeFileCategory::AppManaged,
            "Nằm trong thư mục công cụ phát triển/container — nên dọn bằng công cụ quản lý tương ứng",
        );
    }

    // 5. Có thể xem xét thủ công — chỉ ngoài vùng hệ thống và ứng dụng.
    if let Some(ext_str) = ext.as_deref() {
        let in_personal_drop = ctx
            .personal_drop_dirs
            .iter()
            .any(|dir| is_strictly_within_norm(&norm, dir));

        if in_personal_drop && STANDALONE_INSTALLER_EXTENSIONS.contains(&ext_str) {
            return (
                LargeFileCategory::ManualReview,
                "Bộ cài rời trong Downloads/Desktop — cần tự kiểm tra trước khi xóa",
            );
        }
        if ext_str == "iso" {
            return (
                LargeFileCategory::ManualReview,
                "Ảnh đĩa cài đặt (.iso) ngoài vùng hệ thống/ứng dụng — cần tự kiểm tra",
            );
        }
        if ARCHIVE_EXTENSIONS.contains(&ext_str) {
            return (
                LargeFileCategory::ManualReview,
                "Tệp nén (archive) ngoài vùng hệ thống/ứng dụng — cần tự kiểm tra",
            );
        }
        if MEDIA_EXTENSIONS.contains(&ext_str) {
            return (
                LargeFileCategory::ManualReview,
                "Tệp video/media ngoài vùng hệ thống/ứng dụng — cần tự kiểm tra",
            );
        }
    }

    // 6. Chưa rõ — thiếu căn cứ để phân loại chắc chắn.
    (
        LargeFileCategory::Unknown,
        "Chưa đủ căn cứ từ đường dẫn/đuôi tệp — cần tự xác minh trước khi xử lý",
    )
}

fn record_skipped_detail(
    collect: bool,
    details: &mut Vec<(PathBuf, String)>,
    stats: &mut LargeFilesStats,
    path: &Path,
    reason: String,
) {
    if !collect {
        return;
    }
    if details.len() < MAX_SKIPPED_DETAILS {
        details.push((format_display_path(path), reason));
    } else {
        stats.skipped_details_truncated += 1;
    }
}

fn record_io_error(
    err: &io::Error,
    path: &Path,
    collect_details: bool,
    details: &mut Vec<(PathBuf, String)>,
    stats: &mut LargeFilesStats,
) {
    if is_permission_denied(err) {
        stats.access_denied_count += 1;
    } else {
        stats.other_error_count += 1;
    }
    record_skipped_detail(collect_details, details, stats, path, err.to_string());
}

/// Quét kiểm kê file lớn chỉ đọc bằng biến môi trường hệ thống.
pub fn scan_large_files(options: &LargeFilesOptions) -> Result<LargeFilesReport> {
    let ctx = ClassificationContext::from_system_env()?;
    scan_large_files_with_context(options, &ctx, SystemTime::now())
}

/// Quét kiểm kê file lớn chỉ đọc với `ClassificationContext` và mốc thời gian `now` truyền vào
/// (phục vụ kiểm thử đơn vị và hồi quy xác định).
///
/// Duyệt cây bằng `fs::read_dir` + stack (không dùng `walkdir`) để bảo đảm kiểm tra reparse point,
/// thuộc tính offline/recall và các root bỏ qua (OneDrive, `$Recycle.Bin`, `System Volume Information`)
/// **TRƯỚC** khi gọi `fs::read_dir` lên thư mục con.
pub fn scan_large_files_with_context(
    options: &LargeFilesOptions,
    ctx: &ClassificationContext,
    now: SystemTime,
) -> Result<LargeFilesReport> {
    if options.min_size_bytes == 0 {
        bail!("Ngưỡng --min-size phải lớn hơn 0");
    }
    if options.top_per_group == 0 {
        bail!("Số lượng --top phải lớn hơn 0");
    }

    let canon_root = validate_scan_root(options.path.as_deref(), ctx)?;
    let display_root = format_display_path(&canon_root);

    let mut buckets: [CategoryBucket; 4] = Default::default();
    let mut stats = LargeFilesStats::default();
    let mut skipped_details = Vec::new();

    // Stack duyệt DFS tường minh: chỉ push thư mục con sau khi đã vượt qua toàn bộ kiểm tra an toàn.
    let mut dir_stack = vec![canon_root];

    while let Some(dir) = dir_stack.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(err) => {
                record_io_error(
                    &err,
                    &dir,
                    options.collect_skipped_details,
                    &mut skipped_details,
                    &mut stats,
                );
                continue;
            }
        };

        for entry_res in entries {
            let entry = match entry_res {
                Ok(entry) => entry,
                Err(err) => {
                    record_io_error(
                        &err,
                        &dir,
                        options.collect_skipped_details,
                        &mut skipped_details,
                        &mut stats,
                    );
                    continue;
                }
            };

            stats.scanned_entries += 1;
            let path = entry.path();

            // Trên Windows, `entry.metadata()` đọc trực tiếp từ WIN32_FIND_DATAW (không theo symlink/reparse,
            // không phát sinh syscall phụ và không mở tệp).
            let meta = match dir_entry_metadata_no_follow(&entry) {
                Ok(meta) => meta,
                Err(err) => {
                    record_io_error(
                        &err,
                        &path,
                        options.collect_skipped_details,
                        &mut skipped_details,
                        &mut stats,
                    );
                    continue;
                }
            };

            // 1. Chặn mọi symlink, junction, mount point, cloud reparse TRƯỚC khi đi xuống thư mục con.
            if is_reparse_or_symlink(&meta) {
                stats.skipped_reparse_count += 1;
                record_skipped_detail(
                    options.collect_skipped_details,
                    &mut skipped_details,
                    &mut stats,
                    &path,
                    "symlink/junction/reparse point".to_string(),
                );
                continue;
            }

            // 2. Chặn cloud placeholder (offline / recall-on-open / recall-on-data-access) TRƯỚC khi mở hoặc đọc thư mục.
            if is_cloud_placeholder(&meta) {
                stats.skipped_placeholder_count += 1;
                record_skipped_detail(
                    options.collect_skipped_details,
                    &mut skipped_details,
                    &mut stats,
                    &path,
                    "cloud placeholder (offline/recall)".to_string(),
                );
                continue;
            }

            // 3. Nếu là thư mục thường: kiểm tra OneDrive / $Recycle.Bin / System Volume Information
            //    TRƯỚC khi đẩy vào stack gọi `fs::read_dir`.
            if meta.is_dir() {
                let norm_dir = normalize_for_compare(&path);
                if ctx.is_in_onedrive(&norm_dir) {
                    stats.skipped_onedrive_count += 1;
                    record_skipped_detail(
                        options.collect_skipped_details,
                        &mut skipped_details,
                        &mut stats,
                        &path,
                        "thư mục OneDrive".to_string(),
                    );
                    continue;
                }
                if ctx.is_recycle_bin(&norm_dir) {
                    stats.skipped_recycle_bin_count += 1;
                    record_skipped_detail(
                        options.collect_skipped_details,
                        &mut skipped_details,
                        &mut stats,
                        &path,
                        "$Recycle.Bin (bỏ qua khi kiểm kê)".to_string(),
                    );
                    continue;
                }
                if ctx.is_sys_vol_info(&norm_dir) {
                    stats.skipped_sys_vol_info_count += 1;
                    record_skipped_detail(
                        options.collect_skipped_details,
                        &mut skipped_details,
                        &mut stats,
                        &path,
                        "System Volume Information (vùng khôi phục hệ thống)".to_string(),
                    );
                    continue;
                }
                dir_stack.push(path);
                continue;
            }

            if !meta.is_file() {
                continue;
            }

            let logical_bytes = meta.len();
            if logical_bytes < options.min_size_bytes {
                continue;
            }

            let modified = meta.modified().ok();
            let (category, reason) = classify_path(&path, modified, now, ctx);
            buckets[category.index()].push(
                LargeFileEntry {
                    path: format_display_path(&path),
                    logical_bytes,
                    category,
                    reason,
                },
                options.top_per_group,
            );
        }
    }

    Ok(LargeFilesReport {
        system_drive: ctx.system_drive,
        root: display_root,
        min_size_bytes: options.min_size_bytes,
        top_per_group: options.top_per_group,
        buckets,
        stats,
        skipped_details,
    })
}

#[cfg(test)]
mod tests {
    use std::fs::{self, FileTimes};
    use std::io::{self, ErrorKind};
    use std::path::{Path, PathBuf};
    #[cfg(windows)]
    use std::process::Command;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use proptest::prelude::*;
    use tempfile::TempDir;

    use super::{
        ClassificationContext, ComponentMetaSummary, DEFAULT_MIN_SIZE_ARG, LargeFileCategory,
        LargeFilesOptions, SafePathWalk, classify_path, extract_absolute_disk_drive,
        has_cloud_placeholder_attributes, inspect_path_components_with, is_permission_denied,
        normalize_for_compare, parse_size_bytes, resolve_env_landmark, resolve_system_drive_with,
        scan_large_files_with_context, validate_scan_root,
    };

    fn synthetic_env(key: &str) -> Option<String> {
        match key {
            "SystemDrive" => Some("C:".to_string()),
            "SystemRoot" => Some(r"C:\Windows".to_string()),
            "ProgramFiles" => Some(r"C:\Program Files".to_string()),
            "ProgramFiles(x86)" => Some(r"C:\Program Files (x86)".to_string()),
            "ProgramData" => Some(r"C:\ProgramData".to_string()),
            "USERPROFILE" => Some(r"C:\Users\alice".to_string()),
            "APPDATA" => Some(r"C:\Users\alice\AppData\Roaming".to_string()),
            "LOCALAPPDATA" => Some(r"C:\Users\alice\AppData\Local".to_string()),
            "TEMP" => Some(r"C:\Users\alice\AppData\Local\Temp".to_string()),
            "OneDrive" => Some(r"C:\Users\alice\OneDrive".to_string()),
            _ => None,
        }
    }

    fn synthetic_ctx() -> ClassificationContext {
        ClassificationContext::from_env_with(synthetic_env, false)
            .expect("tạo ClassificationContext synthetic")
    }

    fn test_now() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_750_000_000)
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

    fn write_file_with_mtime(path: &Path, bytes: &[u8], mtime: SystemTime) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("tạo thư mục cha");
        }
        let file = fs::File::create(path).expect("tạo file");
        use std::io::Write;
        (&file).write_all(bytes).expect("ghi nội dung file");
        file.set_times(FileTimes::new().set_modified(mtime))
            .expect("đặt mtime file");
    }

    #[test]
    fn parse_size_bytes_supports_iec_si_and_rejects_invalid() {
        assert_eq!(
            parse_size_bytes(DEFAULT_MIN_SIZE_ARG).unwrap(),
            512 * 1024 * 1024
        );
        assert_eq!(parse_size_bytes("512 mib").unwrap(), 512 * 1024 * 1024);
        assert_eq!(parse_size_bytes("1GiB").unwrap(), 1024 * 1024 * 1024);
        assert_eq!(parse_size_bytes("500MB").unwrap(), 500_000_000);
        assert_eq!(parse_size_bytes("2KiB").unwrap(), 2048);
        assert_eq!(parse_size_bytes("1024").unwrap(), 1024);
        assert_eq!(parse_size_bytes("1024B").unwrap(), 1024);

        assert!(parse_size_bytes("0").is_err());
        assert!(parse_size_bytes("0MiB").is_err());
        assert!(parse_size_bytes("-5MiB").is_err());
        assert!(parse_size_bytes("").is_err());
        assert!(parse_size_bytes("512XiB").is_err());
        assert!(parse_size_bytes("99999999999TiB").is_err());
    }

    #[test]
    fn resolve_system_drive_rejects_missing_or_malformed() {
        assert_eq!(
            resolve_system_drive_with(|k| (k == "SystemDrive").then(|| "c:".to_string())).unwrap(),
            'C'
        );
        assert_eq!(
            resolve_system_drive_with(|k| (k == "SystemDrive").then(|| r"C:\".to_string()))
                .unwrap(),
            'C'
        );
        assert!(resolve_system_drive_with(|_| None).is_err());
        assert!(
            resolve_system_drive_with(|k| (k == "SystemDrive").then(|| "".to_string())).is_err()
        );
        assert!(
            resolve_system_drive_with(|k| (k == "SystemDrive").then(|| r"\\server\share".into()))
                .is_err()
        );
        assert!(
            resolve_system_drive_with(|k| (k == "SystemDrive").then(|| r"C:\Windows".into()))
                .is_err()
        );
    }

    #[test]
    fn extract_absolute_disk_drive_rejects_relative_parent_unc_and_device() {
        assert_eq!(extract_absolute_disk_drive(Path::new(r"C:\")).unwrap(), 'C');
        assert_eq!(
            extract_absolute_disk_drive(Path::new(r"c:\Users\alice")).unwrap(),
            'C'
        );
        assert_eq!(
            extract_absolute_disk_drive(Path::new(r"\\?\C:\Users\alice")).unwrap(),
            'C'
        );
        assert_eq!(
            extract_absolute_disk_drive(Path::new(r"G:\My Drive")).unwrap(),
            'G'
        );

        assert!(extract_absolute_disk_drive(Path::new(r"relative\dir")).is_err());
        assert!(extract_absolute_disk_drive(Path::new(r"C:relative")).is_err());
        assert!(extract_absolute_disk_drive(Path::new(r"C:\Users\..\Windows")).is_err());
        assert!(extract_absolute_disk_drive(Path::new(r"\\server\share\dir")).is_err());
        assert!(extract_absolute_disk_drive(Path::new(r"\\.\C:\Temp")).is_err());
        assert!(extract_absolute_disk_drive(Path::new(r"\\?\Volume{1234}\")).is_err());
    }

    #[test]
    fn resolve_env_landmark_skips_unc_and_other_drives_without_io() {
        // Bỏ qua ngay đường dẫn UNC / ổ khác / thiết bị kể cả khi allow_disk_lookup = true
        assert_eq!(
            resolve_env_landmark(r"\\nonexistent-host\share\dir", 'C', true),
            None
        );
        assert_eq!(
            resolve_env_landmark(r"G:\My Drive\OneDrive", 'C', true),
            None
        );
        assert_eq!(resolve_env_landmark(r"Z:\NetworkShare", 'C', true), None);
        assert_eq!(resolve_env_landmark(r"\\.\C:\Temp", 'C', true), None);
        assert_eq!(resolve_env_landmark(r"relative\path", 'C', true), None);

        // Context bỏ qua mốc env ngoài ổ hệ thống (không thêm vào onedrive_trees / app_managed_trees)
        let ctx = ClassificationContext::from_env_with(
            |k| match k {
                "SystemDrive" => Some("C:".to_string()),
                "OneDrive" => Some(r"G:\My Drive\OneDrive".to_string()),
                "OneDriveCommercial" => Some(r"\\fileserver\share\OneDrive".to_string()),
                "ProgramData" => Some(r"D:\ProgramData".to_string()),
                _ => None,
            },
            true,
        )
        .expect("tạo context không I/O ra ổ ngoài");
        assert!(ctx.onedrive_trees.is_empty());
        assert!(ctx.app_managed_trees.is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn resolve_env_landmark_does_not_canonicalize_across_reparse_point() {
        let base = TempDir::new().expect("tạo tempdir chính");
        let outside = TempDir::new().expect("tạo tempdir ngoài");
        let junction = base.path().join("OneDriveLink");
        create_junction(&junction, outside.path());

        let sys_drive = extract_absolute_disk_drive(base.path()).expect("lấy ổ hệ thống");
        let resolved = resolve_env_landmark(&junction.to_string_lossy(), sys_drive, true)
            .expect("vẫn giữ mốc đã chuẩn hóa mà không đi xuyên junction");

        let canon_outside = normalize_for_compare(&fs::canonicalize(outside.path()).unwrap());
        let expected =
            normalize_for_compare(&fs::canonicalize(base.path()).unwrap().join("OneDriveLink"));

        assert_eq!(resolved, expected);
        assert_ne!(
            resolved, canon_outside,
            "không được canonicalize xuyên qua junction sang đích ngoài"
        );
    }

    #[test]
    fn validate_scan_root_rejects_excluded_roots_before_disk_io_and_rejects_other_drives() {
        let ctx = synthetic_ctx();

        // Từ chối ngay ổ khác / UNC / device / tương đối
        for bad in [
            r"D:\",
            r"G:\My Drive",
            r"Z:\Shared",
            r"\\server\share",
            r"\\.\C:",
            r"relative\path",
            r"C:\Users\alice\..\Windows",
        ] {
            let err = validate_scan_root(Some(Path::new(bad)), &ctx)
                .expect_err(&format!("phải từ chối {bad}"));
            assert!(!format!("{err:#}").is_empty());
        }

        // Từ chối sớm OneDrive / $Recycle.Bin / System Volume Information ở dạng thô
        // (ngay cả khi C:\Users\alice\OneDrive không tồn tại trên máy thật — không báo "không tồn tại").
        let err_od = validate_scan_root(Some(Path::new(r"C:\Users\alice\OneDrive\Docs")), &ctx)
            .expect_err("phải từ chối OneDrive theo dạng thô trước khi chạm đĩa");
        assert!(
            format!("{err_od:#}").contains("OneDrive"),
            "phải báo lý do OneDrive thay vì NotFound: {err_od:#}"
        );

        let err_rb = validate_scan_root(Some(Path::new(r"C:\$Recycle.Bin\S-1-5-21")), &ctx)
            .expect_err("phải từ chối $Recycle.Bin trước khi chạm đĩa");
        assert!(format!("{err_rb:#}").contains("$Recycle.Bin"));

        let err_svi = validate_scan_root(Some(Path::new(r"C:\System Volume Information")), &ctx)
            .expect_err("phải từ chối System Volume Information trước khi chạm đĩa");
        assert!(format!("{err_svi:#}").contains("System Volume Information"));
    }

    #[test]
    fn inspect_path_components_rejects_cloud_placeholder_before_opening_dir() {
        let walk = inspect_path_components_with(Path::new(r"C:\Users\alice\CloudDir"), |p| {
            if p == Path::new(r"C:\Users\alice\CloudDir") {
                Ok(ComponentMetaSummary {
                    is_reparse: false,
                    is_cloud_placeholder: true,
                    is_dir: true,
                })
            } else {
                Ok(ComponentMetaSummary {
                    is_reparse: false,
                    is_cloud_placeholder: false,
                    is_dir: true,
                })
            }
        });

        assert!(matches!(
            walk,
            SafePathWalk::CloudPlaceholder { ref component, .. }
                if component == Path::new(r"C:\Users\alice\CloudDir")
        ));
    }

    #[test]
    fn is_permission_denied_handles_kind_and_win32_error_5() {
        assert!(is_permission_denied(&io::Error::new(
            ErrorKind::PermissionDenied,
            "denied"
        )));
        assert!(is_permission_denied(&io::Error::from_raw_os_error(5)));
        assert!(!is_permission_denied(&io::Error::new(
            ErrorKind::NotFound,
            "missing"
        )));
    }

    #[test]
    fn classification_priority_protects_system_and_app_over_extensions_and_temp() {
        let ctx = synthetic_ctx();
        let now = test_now();
        let old = Some(now - Duration::from_secs(48 * 3600));
        let fresh = Some(now - Duration::from_secs(30 * 60));
        let future = Some(now + Duration::from_secs(3600));

        // 1. Hệ thống / khôi phục luôn thắng mọi đuôi (.mp4, .zip, .vhdx, .msi, pagefile/hiberfil/swapfile).
        for p in [
            r"C:\pagefile.sys",
            r"C:\hiberfil.sys",
            r"C:\swapfile.sys",
            r"C:\Windows\WinSxS\big_archive.zip",
            r"C:\Windows\System32\demo.mp4",
            r"C:\Windows\Temp\old_setup.exe",
            r"C:\Windows\Installer\1a2b3c.msi",
            r"C:\Windows\Installer\patch.msp",
            r"C:\Recovery\WinRE\image.vhdx",
            r"C:\Windows.old\Users\alice\Downloads\video.mp4",
        ] {
            let (cat, _) = classify_path(Path::new(p), old, now, &ctx);
            assert_eq!(
                cat,
                LargeFileCategory::SystemKeep,
                "phải là SystemKeep: {p}"
            );
        }

        // 2. Dữ liệu ứng dụng quan trọng (VM, DB, AI model, mail) thắng cả khi nằm trong %TEMP% đã cũ.
        for p in [
            r"C:\Users\alice\AppData\Local\Temp\ubuntu.vdi",
            r"C:\Users\alice\AppData\Local\Temp\ext4.vhdx",
            r"C:\Users\alice\AppData\Local\Temp\app.mdf",
            r"C:\Users\alice\AppData\Local\Temp\llama.gguf",
            r"C:\Users\alice\Downloads\disk.vmdk",
            r"C:\Program Files\MyApp\intro.mp4",
            r"C:\ProgramData\Vendor\bundle.zip",
            r"C:\Users\alice\AppData\Roaming\App\archive.7z",
        ] {
            let (cat, _) = classify_path(Path::new(p), old, now, &ctx);
            assert_eq!(
                cat,
                LargeFileCategory::AppManaged,
                "phải là AppManaged: {p}"
            );
        }

        // 3. Ngoại lệ hẹp %TEMP%: bộ cài .exe cũ >= 24h trong đúng %TEMP% -> ManualReview.
        let (cat_old_temp, reason_old_temp) = classify_path(
            Path::new(r"C:\Users\alice\AppData\Local\Temp\installer_setup.exe"),
            old,
            now,
            &ctx,
        );
        assert_eq!(cat_old_temp, LargeFileCategory::ManualReview);
        assert!(reason_old_temp.contains("%TEMP%"));

        // 4. File trong %TEMP% mới sửa (< 24h), mtime tương lai (CE8), hoặc không có mtime -> KHÔNG gợi ý dọn.
        for (label, mtime) in [("fresh", fresh), ("future", future), ("missing", None)] {
            let (cat, _) = classify_path(
                Path::new(r"C:\Users\alice\AppData\Local\Temp\recent_installer.exe"),
                mtime,
                now,
                &ctx,
            );
            assert_ne!(
                cat,
                LargeFileCategory::ManualReview,
                "file Temp ({label}) không được gợi ý ManualReview"
            );
            assert_eq!(cat, LargeFileCategory::Unknown);
        }

        // 5. Ngoài vùng bảo vệ/ứng dụng: bộ cài rời trong Downloads, archive, video -> ManualReview.
        for p in [
            r"C:\Users\alice\Downloads\vscode_setup.exe",
            r"C:\Users\alice\Desktop\ubuntu.iso",
            r"C:\Users\alice\Videos\holiday.mp4",
            r"C:\Work\backup_2025.7z",
        ] {
            let (cat, _) = classify_path(Path::new(p), fresh, now, &ctx);
            assert_eq!(
                cat,
                LargeFileCategory::ManualReview,
                "phải là ManualReview: {p}"
            );
        }

        // 6. Thiếu căn cứ -> Unknown (kể cả .exe ở thư mục tự tạo không rõ nguồn).
        for p in [
            r"C:\Work\data.bin",
            r"C:\Custom\tool.exe",
            r"C:\Work\rawdump",
        ] {
            let (cat, _) = classify_path(Path::new(p), old, now, &ctx);
            assert_eq!(cat, LargeFileCategory::Unknown, "phải là Unknown: {p}");
        }
    }

    #[test]
    fn unsafe_temp_env_disables_temp_exception_fail_closed() {
        let now = test_now();
        let old = Some(now - Duration::from_secs(72 * 3600));

        for unsafe_temp in [
            r"C:\Windows\Temp",
            r"C:\",
            r"C:\Users\alice",
            r"C:\Users\alice\AppData\Local",
            r"C:\Program Files",
            r"D:\Temp",
        ] {
            let ctx = ClassificationContext::from_env_with(
                |k| {
                    if k == "TEMP" {
                        Some(unsafe_temp.to_string())
                    } else {
                        synthetic_env(k)
                    }
                },
                false,
            )
            .expect("tạo ctx");
            assert!(
                ctx.validated_temp_dir.is_none(),
                "TEMP không an toàn '{unsafe_temp}' phải bị từ chối fail-closed"
            );
        }

        let ctx_win_temp = ClassificationContext::from_env_with(
            |k| {
                if k == "TEMP" {
                    Some(r"C:\Windows\Temp".to_string())
                } else {
                    synthetic_env(k)
                }
            },
            false,
        )
        .expect("tạo ctx");
        let (cat, _) = classify_path(
            Path::new(r"C:\Windows\Temp\old_setup.exe"),
            old,
            now,
            &ctx_win_temp,
        );
        assert_eq!(cat, LargeFileCategory::SystemKeep);
    }

    #[cfg(windows)]
    #[test]
    fn cloud_placeholder_attribute_predicate_detects_offline_and_recall() {
        assert!(!has_cloud_placeholder_attributes(0x20)); // FILE_ATTRIBUTE_ARCHIVE
        assert!(has_cloud_placeholder_attributes(0x1000)); // OFFLINE
        assert!(has_cloud_placeholder_attributes(0x0004_0000)); // RECALL_ON_OPEN
        assert!(has_cloud_placeholder_attributes(0x0040_0000)); // RECALL_ON_DATA_ACCESS
    }

    #[cfg(windows)]
    #[test]
    fn synthetic_tempdir_scan_skips_entire_subtrees_before_read_dir_and_enforces_temp_exception() {
        let base = TempDir::new().expect("tạo tempdir chính trên ổ hệ thống");
        let outside = TempDir::new().expect("tạo tempdir ngoài");
        let dangling_target = TempDir::new().expect("tạo tempdir sẽ xóa để tạo dangling junction");

        let now = SystemTime::now();
        let old = now - Duration::from_secs(48 * 3600);
        let fresh = now - Duration::from_secs(60);

        let fake_windows = base.path().join("Windows");
        let fake_installer = fake_windows.join("Installer");
        let fake_temp = base.path().join("UserLocal").join("Temp");
        let fake_onedrive = base.path().join("OneDrive");
        let fake_recycle = base.path().join("$Recycle.Bin");
        let fake_svi = base.path().join("System Volume Information");
        let fake_work = base.path().join("Work");

        let payload_big = vec![b'x'; 4096];
        let payload_huge = vec![b'y'; 8192];

        // 1. Windows Installer (SystemKeep)
        write_file_with_mtime(&fake_installer.join("pkg.msi"), &payload_huge, old);
        // 2. Old .exe in validated Temp (ManualReview)
        write_file_with_mtime(&fake_temp.join("old_setup.exe"), &payload_huge, old);
        // 3. .vdi in validated Temp (AppManaged — thắng ngoại lệ Temp)
        write_file_with_mtime(&fake_temp.join("guest.vdi"), &payload_huge, old);
        // 4. Fresh .exe in validated Temp (Unknown — không gợi ý dọn)
        write_file_with_mtime(&fake_temp.join("fresh_setup.exe"), &payload_big, fresh);

        // 5. Cây con sâu trong OneDrive, $Recycle.Bin, System Volume Information -> không được mở read_dir
        write_file_with_mtime(
            &fake_onedrive
                .join("Nested")
                .join("Deep")
                .join("cloud_video.mp4"),
            &payload_huge,
            old,
        );
        write_file_with_mtime(
            &fake_onedrive.join("Nested").join("second.zip"),
            &payload_huge,
            old,
        );
        write_file_with_mtime(
            &fake_recycle.join("S-1-5-21").join("deleted_big.iso"),
            &payload_huge,
            old,
        );
        write_file_with_mtime(
            &fake_svi.join("Snapshot").join("restore_point.dat"),
            &payload_huge,
            old,
        );

        // 6. Junction hợp lệ trỏ ra ngoài + dangling junction (nếu gọi read_dir sẽ phát sinh lỗi NotFound)
        write_file_with_mtime(
            &outside.path().join("Sub").join("outside_secret.mp4"),
            &payload_huge,
            old,
        );
        create_junction(&base.path().join("junction_out"), outside.path());
        create_junction(
            &base.path().join("junction_dangling"),
            dangling_target.path(),
        );
        drop(dangling_target);

        // 7. File nhỏ hơn ngưỡng -> không xuất hiện
        write_file_with_mtime(&fake_work.join("tiny.mp4"), b"tiny", old);

        let sys_drive = extract_absolute_disk_drive(base.path()).expect("lấy ổ đĩa tempdir");
        let canon_base = fs::canonicalize(base.path()).expect("canonicalize base");
        let norm_base = normalize_for_compare(&canon_base);

        let ctx = ClassificationContext {
            system_drive: sys_drive,
            system_drive_root: PathBuf::from(format!("{}:\\", sys_drive.to_ascii_lowercase())),
            system_root: Some(norm_base.join("windows")),
            windows_installer_dir: Some(norm_base.join("windows").join("installer")),
            windows_winsxs_dir: Some(norm_base.join("windows").join("winsxs")),
            system_extra_trees: Vec::new(),
            app_managed_trees: vec![norm_base.join("userlocal")],
            personal_drop_dirs: Vec::new(),
            onedrive_trees: vec![norm_base.join("onedrive")],
            recycle_bin_dir: norm_base.join("$recycle.bin"),
            sys_vol_info_dir: norm_base.join("system volume information"),
            validated_temp_dir: Some(norm_base.join("userlocal").join("temp")),
        };

        let report = scan_large_files_with_context(
            &LargeFilesOptions {
                path: Some(base.path().to_path_buf()),
                min_size_bytes: 2048,
                top_per_group: 10,
                collect_skipped_details: true,
            },
            &ctx,
            now,
        )
        .expect("quét large-files thành công");

        let sys_items = &report.buckets[LargeFileCategory::SystemKeep.index()].items;
        let app_items = &report.buckets[LargeFileCategory::AppManaged.index()].items;
        let manual_items = &report.buckets[LargeFileCategory::ManualReview.index()].items;
        let unknown_items = &report.buckets[LargeFileCategory::Unknown.index()].items;

        assert_eq!(sys_items.len(), 1);
        assert!(sys_items[0].path.ends_with("pkg.msi"));

        assert_eq!(app_items.len(), 1);
        assert!(app_items[0].path.ends_with("guest.vdi"));

        assert_eq!(manual_items.len(), 1);
        assert!(manual_items[0].path.ends_with("old_setup.exe"));

        assert_eq!(unknown_items.len(), 1);
        assert!(unknown_items[0].path.ends_with("fresh_setup.exe"));

        // Cả 2 junction (gồm dangling) bị bỏ qua TRƯỚC read_dir nên không sinh lỗi I/O nào.
        assert_eq!(report.stats.skipped_reparse_count, 2);
        assert_eq!(report.stats.skipped_onedrive_count, 1);
        assert_eq!(report.stats.skipped_recycle_bin_count, 1);
        assert_eq!(report.stats.skipped_sys_vol_info_count, 1);
        assert_eq!(
            report.stats.other_error_count, 0,
            "dangling junction không được gọi read_dir nên phải có 0 lỗi khác"
        );
        assert_eq!(report.stats.access_denied_count, 0);

        // Tổng entry đã duyệt khớp đúng 15 mục (không mở bất kỳ mục con nào trong cây bị bỏ qua).
        assert_eq!(
            report.stats.scanned_entries, 15,
            "không được duyệt bất kỳ mục con nào trong cây bị bỏ qua"
        );

        // Chặn --path đi xuyên qua junction (CE12)
        let err = validate_scan_root(Some(&base.path().join("junction_out")), &ctx)
            .expect_err("phải chặn --path là junction");
        assert!(format!("{err:#}").contains("symlink/junction/reparse"));

        // Chặn --path trỏ thẳng vào OneDrive / $Recycle.Bin / System Volume Information
        assert!(
            validate_scan_root(Some(&fake_onedrive), &ctx)
                .unwrap_err()
                .to_string()
                .contains("OneDrive")
        );
        assert!(
            validate_scan_root(Some(&fake_recycle), &ctx)
                .unwrap_err()
                .to_string()
                .contains("$Recycle.Bin")
        );
        assert!(
            validate_scan_root(Some(&fake_svi), &ctx)
                .unwrap_err()
                .to_string()
                .contains("System Volume Information")
        );
    }

    #[cfg(windows)]
    #[test]
    fn top_n_ordering_is_deterministic_and_tracks_total_matched() {
        let dir = TempDir::new().expect("tạo tempdir");
        let now = SystemTime::now();
        let old = now - Duration::from_secs(48 * 3600);

        write_file_with_mtime(&dir.path().join("b_tie.zip"), &vec![1u8; 4096], old);
        write_file_with_mtime(&dir.path().join("a_tie.zip"), &vec![1u8; 4096], old);
        write_file_with_mtime(&dir.path().join("largest.zip"), &vec![1u8; 8192], old);
        write_file_with_mtime(&dir.path().join("smallest.zip"), &vec![1u8; 2048], old);

        let sys_drive = extract_absolute_disk_drive(dir.path()).expect("lấy ổ đĩa");
        let ctx = ClassificationContext {
            system_drive: sys_drive,
            system_drive_root: PathBuf::from(format!("{}:\\", sys_drive.to_ascii_lowercase())),
            system_root: None,
            windows_installer_dir: None,
            windows_winsxs_dir: None,
            system_extra_trees: Vec::new(),
            app_managed_trees: Vec::new(),
            personal_drop_dirs: Vec::new(),
            onedrive_trees: Vec::new(),
            recycle_bin_dir: PathBuf::from(r"c:\$recycle.bin"),
            sys_vol_info_dir: PathBuf::from(r"c:\system volume information"),
            validated_temp_dir: None,
        };

        let report = scan_large_files_with_context(
            &LargeFilesOptions {
                path: Some(dir.path().to_path_buf()),
                min_size_bytes: 2048,
                top_per_group: 2,
                collect_skipped_details: false,
            },
            &ctx,
            now,
        )
        .expect("quét thành công");

        let bucket = &report.buckets[LargeFileCategory::ManualReview.index()];
        assert_eq!(bucket.total_matched, 4, "phải đếm đủ tổng số mục khớp");
        assert_eq!(bucket.items.len(), 2, "chỉ giữ tối đa top=2");
        assert!(bucket.items[0].path.ends_with("largest.zip"));
        assert!(
            bucket.items[1].path.ends_with("a_tie.zip"),
            "khi hòa dung lượng phải xếp đường dẫn tăng dần ổn định"
        );
    }

    #[cfg(windows)]
    #[test]
    fn scan_large_files_is_strictly_read_only_and_handles_hard_links() {
        let dir = TempDir::new().expect("tạo tempdir");
        let now = SystemTime::now();
        let old = now - Duration::from_secs(48 * 3600);

        let original = dir.path().join("movie_orig.mp4");
        let hardlink = dir.path().join("movie_link.mp4");
        write_file_with_mtime(&original, &vec![42u8; 4096], old);
        fs::hard_link(&original, &hardlink).expect("tạo hard link");

        let before_meta = fs::symlink_metadata(&original).expect("metadata trước");
        let sys_drive = extract_absolute_disk_drive(dir.path()).expect("lấy ổ đĩa");
        let ctx = ClassificationContext {
            system_drive: sys_drive,
            system_drive_root: PathBuf::from(format!("{}:\\", sys_drive.to_ascii_lowercase())),
            system_root: None,
            windows_installer_dir: None,
            windows_winsxs_dir: None,
            system_extra_trees: Vec::new(),
            app_managed_trees: Vec::new(),
            personal_drop_dirs: Vec::new(),
            onedrive_trees: Vec::new(),
            recycle_bin_dir: PathBuf::from(r"c:\$recycle.bin"),
            sys_vol_info_dir: PathBuf::from(r"c:\system volume information"),
            validated_temp_dir: None,
        };

        let report = scan_large_files_with_context(
            &LargeFilesOptions {
                path: Some(dir.path().to_path_buf()),
                min_size_bytes: 2048,
                top_per_group: 10,
                collect_skipped_details: false,
            },
            &ctx,
            now,
        )
        .expect("quét thành công");

        let after_meta = fs::symlink_metadata(&original).expect("metadata sau");
        assert_eq!(before_meta.len(), after_meta.len());
        assert_eq!(
            before_meta.modified().ok(),
            after_meta.modified().ok(),
            "quét chỉ đọc không được làm thay đổi mtime"
        );
        assert!(original.exists() && hardlink.exists());

        let manual = &report.buckets[LargeFileCategory::ManualReview.index()];
        assert_eq!(manual.total_matched, 2);
        assert_eq!(manual.items[0].logical_bytes, 4096);
        assert_eq!(manual.items[1].logical_bytes, 4096);
    }

    proptest! {
        #[test]
        fn prop_system_zone_never_downgrades_to_manual_review(
            sub in "[a-zA-Z0-9_]{1,8}",
            ext in prop_oneof!["mp4", "zip", "iso", "exe", "vdi", "gguf", "msi", "bin"]
        ) {
            let ctx = synthetic_ctx();
            let now = test_now();
            let old = Some(now - Duration::from_secs(72 * 3600));
            let path = PathBuf::from(format!(r"C:\Windows\{sub}\sample.{ext}"));
            let (cat, _) = classify_path(&path, old, now, &ctx);
            prop_assert_eq!(cat, LargeFileCategory::SystemKeep);
        }

        #[test]
        fn prop_classify_never_panics_on_arbitrary_unicode(
            raw in any::<String>(),
            has_mtime in any::<bool>(),
            age_secs in 0u64..200_000,
        ) {
            let ctx = synthetic_ctx();
            let now = test_now();
            let mtime = has_mtime.then(|| now - Duration::from_secs(age_secs));
            let _ = classify_path(Path::new(&raw), mtime, now, &ctx);
        }
    }
}
