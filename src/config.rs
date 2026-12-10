use std::collections::HashSet;
use std::env;
use std::fmt;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::delete::{is_forbidden, resolve_forbidden_lists_with};
use crate::process::{ProcessQueryError, find_running_matches};
use crate::scan::is_reparse_or_symlink;
use crate::targets::{Filter, Target};

/// Bộ quy tắc mặc định được nhúng trực tiếp vào binary tại thời điểm biên dịch.
pub const DEFAULT_RULES_TOML: &str = include_str!("../rules/default.toml");

const SUPPORTED_SCHEMA_VERSION: u32 = 1;
pub const ADMIN_UNSUPPORTED_REASON: &str = "cần admin — hỗ trợ từ v0.4";

fn default_true() -> bool {
    true
}

/// Trường `path` trong TOML chấp nhận 1 đường dẫn đơn hoặc mảng nhiều đường dẫn.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum RulePath {
    Single(String),
    Multiple(Vec<String>),
}

impl RulePath {
    pub fn as_slice(&self) -> &[String] {
        match self {
            RulePath::Single(path) => std::slice::from_ref(path),
            RulePath::Multiple(paths) => paths.as_slice(),
        }
    }
}

/// Cấu trúc gốc của file `rules.toml`.
/// Dùng `deny_unknown_fields` để phát hiện ngay khi người dùng gõ sai tên trường.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RulesConfig {
    pub version: u32,
    #[serde(default)]
    pub rule: Vec<Rule>,
}

/// Một rule dọn dẹp khai báo trong `[[rule]]`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub id: String,
    pub name: String,
    pub path: RulePath,
    #[serde(default = "default_true")]
    pub recursive: bool,
    #[serde(default)]
    pub min_age_days: u64,
    pub file_prefix: Option<String>,
    pub file_suffix: Option<String>,
    #[serde(default)]
    pub skip_if_running: Vec<String>,
    #[serde(default)]
    pub requires_admin: bool,
}

impl Rule {
    /// Trả về danh sách chuỗi đường dẫn gốc khai báo trong rule.
    pub fn paths(&self) -> &[String] {
        self.path.as_slice()
    }

    /// Tạo bộ lọc tên file từ các trường tùy chọn `file_prefix` và `file_suffix`.
    pub fn filter(&self) -> Filter {
        let prefix = self.file_prefix.clone().unwrap_or_default();
        let suffix = self.file_suffix.clone().unwrap_or_default();
        if prefix.is_empty() && suffix.is_empty() {
            Filter::All
        } else {
            Filter::FileNamePrefixSuffix { prefix, suffix }
        }
    }

    /// Rule có yêu cầu kiểm tra tiến trình đang chạy trước khi dọn hay không.
    pub fn has_process_condition(&self) -> bool {
        !self.skip_if_running.is_empty()
    }

    /// Trả về danh sách các tiến trình trong `skip_if_running` đang chạy.
    pub fn matching_running_processes(&self, running: &HashSet<String>) -> Vec<String> {
        find_running_matches(&self.skip_if_running, running)
    }

    /// Chuyển một root đã mở rộng thành `Target` độc lập để truyền vào `scan` hoặc `delete::execute`.
    pub fn to_target(&self, root: PathBuf) -> Target {
        Target {
            id: self.id.clone(),
            name: self.name.clone(),
            root,
            filter: self.filter(),
            recursive: self.recursive,
            min_age_days: self.min_age_days,
        }
    }
}

/// Nguồn nạp file rules thực tế được sử dụng.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuleSource {
    CliFile(PathBuf),
    UserConfig(PathBuf),
    BuiltInDefault,
}

impl fmt::Display for RuleSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RuleSource::CliFile(path) | RuleSource::UserConfig(path) => {
                write!(f, "{}", path.display())
            }
            RuleSource::BuiltInDefault => write!(f, "mặc định (nhúng sẵn)"),
        }
    }
}

/// Một root bị bỏ qua trong quá trình phân giải (vd tổ tiên là junction — CE12, hoặc lỗi đọc metadata).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedRoot {
    pub path: PathBuf,
    pub reason: String,
}

/// Trạng thái thực thi của một rule sau khi phân giải.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuleStatus {
    /// Hợp lệ và sẵn sàng chạy cho cả `scan` và `clean`.
    Ok,
    /// Bỏ qua hoàn toàn ở cả `scan` và `clean` (vd `requires_admin`, thiếu biến môi trường).
    Skipped(String),
    /// Tiến trình tương ứng đang chạy: `scan` vẫn thống kê kèm ghi chú, `clean` bỏ qua.
    ProcessRunning(Vec<String>),
    /// Không lấy được danh sách tiến trình đáng tin cậy (fail-closed): `scan` vẫn thống kê kèm ghi chú, `clean` bỏ qua.
    ProcessCheckFailed(String),
}

/// Rule sau khi đã mở rộng `%VAR%`, mở rộng wildcard `*` (có kiểm tra CE12) và đánh giá điều kiện chạy.
#[derive(Debug, Clone)]
pub struct ResolvedRule {
    pub rule: Rule,
    pub roots: Vec<PathBuf>,
    pub skipped_roots: Vec<SkippedRoot>,
    pub status: RuleStatus,
    pub has_wildcard: bool,
}

/// Kết quả mở rộng biến môi trường `%VAR%`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvExpansion {
    pub expanded: String,
    pub missing: Vec<String>,
}

fn system_env(name: &str) -> Option<String> {
    env::var(name).ok().filter(|v| !v.is_empty())
}

/// Mở rộng các biến môi trường dạng `%VAR%` trong chuỗi đường dẫn bằng nguồn `get_env`.
/// Biến không tồn tại hoặc rỗng được gom vào `missing` thay vì panic.
pub fn expand_env_vars_with<F>(input: &str, get_env: F) -> EnvExpansion
where
    F: Fn(&str) -> Option<String>,
{
    let mut expanded = String::with_capacity(input.len());
    let mut missing = Vec::new();
    let bytes = input.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(rel_end) = bytes[i + 1..].iter().position(|&b| b == b'%')
        {
            let end = i + 1 + rel_end;
            let var_name = &input[i + 1..end];
            if var_name.is_empty() {
                expanded.push('%');
            } else if let Some(val) = get_env(var_name).filter(|v| !v.is_empty()) {
                expanded.push_str(&val);
            } else {
                if !missing
                    .iter()
                    .any(|m: &String| m.eq_ignore_ascii_case(var_name))
                {
                    missing.push(var_name.to_string());
                }
                expanded.push_str(&input[i..=end]);
            }
            i = end + 1;
            continue;
        }

        // Lấy đúng 1 ký tự UTF-8 tiếp theo để tránh cắt giữa chuỗi đa byte.
        let ch = input[i..].chars().next().unwrap_or_default();
        expanded.push(ch);
        i += ch.len_utf8();
    }

    EnvExpansion { expanded, missing }
}

/// Nạp rules theo thứ tự ưu tiên:
/// 1. `--rules <file>`
/// 2. `%APPDATA%\cleanup\rules.toml` (nếu tồn tại)
/// 3. Bộ mặc định nhúng sẵn (`rules/default.toml`)
pub fn load_rules(cli_path: Option<&Path>) -> Result<(RulesConfig, RuleSource)> {
    if let Some(path) = cli_path {
        let cfg = load_and_validate_file(path)?;
        return Ok((cfg, RuleSource::CliFile(path.to_path_buf())));
    }

    if let Some(app_data) = system_env("APPDATA") {
        let user_path = PathBuf::from(app_data).join("cleanup").join("rules.toml");
        match fs::symlink_metadata(&user_path) {
            Ok(_) => {
                let cfg = load_and_validate_file(&user_path)?;
                return Ok((cfg, RuleSource::UserConfig(user_path)));
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => {
                return Err(err).with_context(|| {
                    format!(
                        "Không thể kiểm tra file cấu hình người dùng: {}",
                        user_path.display()
                    )
                });
            }
        }
    }

    let cfg = parse_rules_str(DEFAULT_RULES_TOML)
        .context("Lỗi nội bộ: bộ rules mặc định nhúng sẵn không hợp lệ")?;
    validate_config(&cfg).context("Lỗi nội bộ: bộ rules mặc định nhúng sẵn không đạt validate")?;
    Ok((cfg, RuleSource::BuiltInDefault))
}

/// Đọc, parse và validate một file `rules.toml` cụ thể (dùng cho `--rules` và `rules --check`).
pub fn load_and_validate_file(path: &Path) -> Result<RulesConfig> {
    let content = fs::read_to_string(path)
        .with_context(|| format!("Không thể đọc file rules: {}", path.display()))?;
    let cfg = parse_rules_str(&content)
        .with_context(|| format!("File rules không đúng định dạng TOML: {}", path.display()))?;
    validate_config(&cfg)
        .with_context(|| format!("File rules không hợp lệ: {}", path.display()))?;
    Ok(cfg)
}

/// Parse nội dung chuỗi TOML thành `RulesConfig`.
pub fn parse_rules_str(content: &str) -> Result<RulesConfig> {
    toml::from_str::<RulesConfig>(content).context("Không thể parse cấu hình rules TOML")
}

/// Kiểm tra id có hợp lệ (`[a-z0-9_]+`) hay không.
fn is_valid_rule_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// Tách các thành phần đường dẫn theo cả `\` và `/` để kiểm tra cú pháp `..` và wildcard `*`.
fn split_path_segments(raw: &str) -> impl Iterator<Item = &str> {
    raw.split(['\\', '/']).filter(|seg| !seg.is_empty())
}

fn contains_parent_dir_segment(raw: &str) -> bool {
    split_path_segments(raw).any(|seg| seg == "..")
        || Path::new(raw)
            .components()
            .any(|c| matches!(c, Component::ParentDir))
}

fn find_invalid_wildcard_segments(raw: &str) -> Vec<&str> {
    split_path_segments(raw)
        .filter(|seg| seg.contains('*') && *seg != "*")
        .collect()
}

fn has_wildcard_segment(raw: &str) -> bool {
    split_path_segments(raw).any(|seg| seg == "*")
}

/// Kiểm tra đường dẫn tuyệt đối trên Windows (phải có cả ổ đĩa/UNC prefix và root `\`).
fn is_absolute_windows_path(raw: &str) -> bool {
    let path = Path::new(raw);
    if !path.is_absolute() {
        return false;
    }
    #[cfg(windows)]
    {
        let mut comps = path.components();
        matches!(
            (comps.next(), comps.next()),
            (Some(Component::Prefix(_)), Some(Component::RootDir))
        )
    }
    #[cfg(not(windows))]
    {
        true
    }
}

/// Trích tiền tố đường dẫn đứng trước thành phần `*` đầu tiên.
fn prefix_before_first_wildcard(path: &Path) -> PathBuf {
    let mut prefix = PathBuf::new();
    for comp in path.components() {
        if let Component::Normal(part) = comp
            && part == "*"
        {
            break;
        }
        prefix.push(comp.as_os_str());
    }
    prefix
}

fn is_not_found_or_not_dir(err: &io::Error) -> bool {
    err.kind() == ErrorKind::NotFound
        || err.kind() == ErrorKind::NotADirectory
        || matches!(err.raw_os_error(), Some(2 | 3 | 267))
}

/// Chuẩn hóa đường dẫn ngay cả khi phần đuôi chưa tồn tại trên đĩa:
/// tìm tổ tiên gần nhất còn tồn tại, `canonicalize` tổ tiên đó (để mở rộng tên ngắn 8.3 — CE6
/// và chuẩn hóa tiền tố `\\?\` — CE5), rồi nối các thành phần chưa tồn tại vào sau.
pub(crate) fn canonicalize_best_effort(path: &Path) -> io::Result<PathBuf> {
    match fs::canonicalize(path) {
        Ok(canon) => return Ok(canon),
        Err(err) if !is_not_found_or_not_dir(&err) => return Err(err),
        Err(_) => {}
    }

    let mut existing_ancestor: Option<(PathBuf, PathBuf)> = None;
    for anc in path.ancestors().skip(1) {
        if anc.as_os_str().is_empty() {
            break;
        }
        match fs::canonicalize(anc) {
            Ok(canon_anc) => {
                let tail = path.strip_prefix(anc).unwrap_or(Path::new(""));
                existing_ancestor = Some((canon_anc, tail.to_path_buf()));
                break;
            }
            Err(err) if is_not_found_or_not_dir(&err) => continue,
            Err(err) => return Err(err),
        }
    }

    if let Some((mut base, tail)) = existing_ancestor {
        for comp in tail.components() {
            if let Component::Normal(part) = comp {
                base.push(part);
            }
        }
        Ok(base)
    } else {
        Ok(path.to_path_buf())
    }
}

/// Validate toàn bộ cấu hình rules dùng biến môi trường hệ thống, gom HẾT lỗi trong một lần.
pub fn validate_config(config: &RulesConfig) -> Result<()> {
    validate_config_with(config, system_env).map_err(|errors| {
        let joined = errors
            .into_iter()
            .map(|e| format!("  - {e}"))
            .collect::<Vec<_>>()
            .join("\n");
        anyhow::anyhow!("Phát hiện lỗi trong cấu hình rules:\n{joined}")
    })
}

/// Chuẩn hóa phần tiền tố sạch (đứng trước `reparse_component`) mà KHÔNG đi xuyên qua reparse point,
/// rồi nối phần đuôi chưa chuẩn hóa vào sau để vẫn kiểm tra được thư mục cấm cho các tổ tiên sạch.
fn canonicalize_without_crossing_reparse(
    full_path: &Path,
    reparse_component: &Path,
) -> io::Result<PathBuf> {
    let Some(clean_parent) = reparse_component.parent() else {
        return Ok(full_path.to_path_buf());
    };
    if clean_parent.as_os_str().is_empty() {
        return Ok(full_path.to_path_buf());
    }
    let mut base = fs::canonicalize(clean_parent)?;
    if let Ok(tail) = full_path.strip_prefix(clean_parent) {
        for comp in tail.components() {
            if let Component::Normal(part) = comp {
                base.push(part);
            }
        }
    }
    Ok(base)
}

/// Validate toàn bộ cấu hình rules với hàm đọc biến môi trường truyền vào (phục vụ unit test / proptest).
/// Báo HẾT tất cả lỗi cùng lúc, mỗi lỗi liên quan đến rule đều ghi kèm `id` của rule đó.
pub fn validate_config_with<F>(
    config: &RulesConfig,
    get_env: F,
) -> std::result::Result<(), Vec<String>>
where
    F: Fn(&str) -> Option<String>,
{
    validate_config_with_meta(config, get_env, |p| fs::symlink_metadata(p))
}

fn validate_config_with_meta<F, M>(
    config: &RulesConfig,
    get_env: F,
    read_meta: M,
) -> std::result::Result<(), Vec<String>>
where
    F: Fn(&str) -> Option<String>,
    M: Fn(&Path) -> io::Result<fs::Metadata>,
{
    let mut errors = Vec::new();

    if config.version != SUPPORTED_SCHEMA_VERSION {
        errors.push(format!(
            "version = {} không được hỗ trợ (chỉ hỗ trợ version = {SUPPORTED_SCHEMA_VERSION})",
            config.version
        ));
    }

    let (forbidden_exact, forbidden_trees) =
        resolve_forbidden_lists_with(|k| get_env(k).map(PathBuf::from));

    let mut seen_ids = HashSet::new();

    for rule in &config.rule {
        let id_label = if rule.id.is_empty() {
            "<rỗng>"
        } else {
            rule.id.as_str()
        };

        if !is_valid_rule_id(&rule.id) {
            errors.push(format!(
                "[rule '{id_label}']: id không hợp lệ (chỉ được chứa [a-z0-9_] và không rỗng)"
            ));
        } else if !seen_ids.insert(rule.id.clone()) {
            errors.push(format!("[rule '{id_label}']: id bị trùng lặp"));
        }

        if rule.name.trim().is_empty() {
            errors.push(format!(
                "[rule '{id_label}']: trường 'name' không được để trống"
            ));
        }

        let paths = rule.paths();
        if paths.is_empty() {
            errors.push(format!(
                "[rule '{id_label}']: danh sách 'path' không được rỗng"
            ));
            continue;
        }

        for raw_path in paths {
            if raw_path.trim().is_empty() {
                errors.push(format!("[rule '{id_label}']: path không được để trống"));
                continue;
            }

            let raw_has_parent_dir = contains_parent_dir_segment(raw_path);
            if raw_has_parent_dir {
                errors.push(format!(
                    "[rule '{id_label}']: path '{raw_path}' không được chứa thành phần '..'"
                ));
            }

            let raw_bad_wildcards = find_invalid_wildcard_segments(raw_path);
            for bad in &raw_bad_wildcards {
                errors.push(format!(
                    "[rule '{id_label}']: path '{raw_path}' chứa wildcard không hợp lệ '{bad}' ('*' chỉ hợp lệ khi đứng nguyên một thành phần đường dẫn)"
                ));
            }

            let exp = expand_env_vars_with(raw_path, &get_env);
            if !exp.missing.is_empty() {
                // Nếu path không bắt đầu bằng %VAR% mà vẫn là tương đối thì vẫn báo lỗi ngay.
                if !raw_path.starts_with('%') && !is_absolute_windows_path(raw_path) {
                    errors.push(format!(
                        "[rule '{id_label}']: path '{raw_path}' phải là đường dẫn tuyệt đối"
                    ));
                }
                continue;
            }

            if exp.expanded.trim().is_empty() {
                errors.push(format!(
                    "[rule '{id_label}']: path '{raw_path}' rỗng sau khi mở rộng biến môi trường"
                ));
                continue;
            }

            let exp_has_parent_dir = contains_parent_dir_segment(&exp.expanded);
            if exp_has_parent_dir && !raw_has_parent_dir {
                errors.push(format!(
                    "[rule '{id_label}']: path '{raw_path}' sau khi mở rộng ('{}') chứa thành phần '..'",
                    exp.expanded
                ));
            }

            let exp_bad_wildcards = find_invalid_wildcard_segments(&exp.expanded);
            if raw_bad_wildcards.is_empty() {
                for bad in &exp_bad_wildcards {
                    errors.push(format!(
                        "[rule '{id_label}']: path '{raw_path}' sau khi mở rộng chứa wildcard không hợp lệ '{bad}'"
                    ));
                }
            }

            if !is_absolute_windows_path(&exp.expanded) {
                errors.push(format!(
                    "[rule '{id_label}']: path '{raw_path}' (mở rộng: '{}') phải là đường dẫn tuyệt đối",
                    exp.expanded
                ));
                continue;
            }

            if raw_has_parent_dir
                || exp_has_parent_dir
                || !raw_bad_wildcards.is_empty()
                || !exp_bad_wildcards.is_empty()
            {
                continue;
            }

            let expanded_path = PathBuf::from(&exp.expanded);
            let check_target = if has_wildcard_segment(&exp.expanded) {
                prefix_before_first_wildcard(&expanded_path)
            } else {
                expanded_path
            };

            // CE12: Kiểm tra reparse point theo từng thành phần TRƯỚC mọi lệnh canonicalize.
            match check_ancestors_no_reparse_with(&check_target, &read_meta) {
                AncestorCheck::ExistsDir
                | AncestorCheck::ExistsNotDir
                | AncestorCheck::NotFound => match canonicalize_best_effort(&check_target) {
                    Ok(canon) => {
                        if is_forbidden(&canon, &forbidden_exact, &forbidden_trees) {
                            errors.push(format!(
                                "[rule '{id_label}']: path '{raw_path}' trỏ vào hoặc là thư mục cha của thư mục cấm ('{}')",
                                exp.expanded
                            ));
                        }
                    }
                    Err(err) => {
                        errors.push(format!(
                            "[rule '{id_label}']: không thể kiểm tra thư mục cấm cho path '{raw_path}': {err}"
                        ));
                    }
                },
                AncestorCheck::ReparsePoint { component } => {
                    // Không canonicalize xuyên qua reparse point; chỉ kiểm tra danh sách cấm trên phần tổ tiên sạch,
                    // còn bản thân root dính reparse sẽ do khâu resolve bỏ qua và báo rõ lý do (kể cả ở `rules --check`).
                    match canonicalize_without_crossing_reparse(&check_target, &component) {
                        Ok(non_traversing) => {
                            if is_forbidden(&non_traversing, &forbidden_exact, &forbidden_trees) {
                                errors.push(format!(
                                    "[rule '{id_label}']: path '{raw_path}' trỏ vào hoặc là thư mục cha của thư mục cấm ('{}')",
                                    exp.expanded
                                ));
                            }
                        }
                        Err(err) => {
                            errors.push(format!(
                                "[rule '{id_label}']: không thể kiểm tra tổ tiên trước symlink/junction '{}' của path '{raw_path}': {err}",
                                component.display()
                            ));
                        }
                    }
                }
                AncestorCheck::MetadataError { component, error } => {
                    // Fail-closed: lỗi đọc metadata (khác NotFound) không bao giờ được coi là an toàn.
                    errors.push(format!(
                        "[rule '{id_label}']: không đọc được metadata tại '{}' khi kiểm tra path '{raw_path}': {error}",
                        component.display()
                    ));
                }
            }
        }
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

/// Lọc danh sách rule theo `--only <id>`. Báo lỗi rõ ràng nếu `id` không tồn tại.
pub fn filter_rules_by_id(rules: Vec<Rule>, only: Option<&str>) -> Result<Vec<Rule>> {
    let Some(only_id) = only else {
        return Ok(rules);
    };

    let available: Vec<String> = rules.iter().map(|r| r.id.clone()).collect();
    let matched: Vec<Rule> = rules.into_iter().filter(|r| r.id == only_id).collect();
    if matched.is_empty() {
        bail!(
            "Không tìm thấy rule '{}'. Các rule hợp lệ: {}",
            only_id,
            available.join(", ")
        );
    }
    Ok(matched)
}

/// Kết quả kiểm tra từ gốc xuống từng thành phần của đường dẫn chưa canonicalize bằng `symlink_metadata` (CE12).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AncestorCheck {
    ExistsDir,
    ExistsNotDir,
    NotFound,
    ReparsePoint { component: PathBuf },
    MetadataError { component: PathBuf, error: String },
}

/// Phân loại kết quả `symlink_metadata` trên một thành phần đường dẫn để dễ kiểm chứng đơn vị
/// (đảm bảo lỗi đọc metadata khác `NotFound` không bao giờ bị chuyển thành đường dẫn an toàn).
fn classify_component_metadata(
    component: PathBuf,
    is_last: bool,
    meta_res: io::Result<fs::Metadata>,
) -> Option<AncestorCheck> {
    match meta_res {
        Ok(meta) => {
            if is_reparse_or_symlink(&meta) {
                return Some(AncestorCheck::ReparsePoint { component });
            }
            if !is_last && !meta.is_dir() {
                return Some(AncestorCheck::NotFound);
            }
            if is_last {
                return Some(if meta.is_dir() {
                    AncestorCheck::ExistsDir
                } else {
                    AncestorCheck::ExistsNotDir
                });
            }
            None
        }
        Err(err) if err.kind() == ErrorKind::NotFound => Some(AncestorCheck::NotFound),
        Err(err) => Some(AncestorCheck::MetadataError {
            component,
            error: err.to_string(),
        }),
    }
}

/// Duyệt từ gốc xuống từng thành phần của đường dẫn chưa canonicalize bằng `fs::symlink_metadata` (CE12).
/// Không bao giờ chuyển lỗi đọc metadata (khác `NotFound`) thành đường dẫn an toàn.
pub(crate) fn check_ancestors_no_reparse(path: &Path) -> AncestorCheck {
    check_ancestors_no_reparse_with(path, |p| fs::symlink_metadata(p))
}

/// Phiên bản tiêm hàm đọc metadata cho `check_ancestors_no_reparse` (phục vụ kiểm thử lỗi metadata).
fn check_ancestors_no_reparse_with<F>(path: &Path, read_meta: F) -> AncestorCheck
where
    F: Fn(&Path) -> io::Result<fs::Metadata>,
{
    let components: Vec<Component<'_>> = path.components().collect();
    let mut current = PathBuf::new();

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
                return AncestorCheck::MetadataError {
                    component: path.to_path_buf(),
                    error: "đường dẫn chứa thành phần '..' không hợp lệ".to_string(),
                };
            }
            Component::Normal(part) => {
                current.push(part);
            }
        }

        if let Some(result) =
            classify_component_metadata(current.clone(), is_last, read_meta(&current))
        {
            return result;
        }
    }

    AncestorCheck::NotFound
}

/// Phân giải danh sách rule dùng biến môi trường hệ thống.
pub fn resolve_rules(
    rules: &[Rule],
    processes: Option<Result<&HashSet<String>, &ProcessQueryError>>,
) -> Vec<ResolvedRule> {
    resolve_rules_with(rules, system_env, processes)
}

/// Phân giải danh sách rule với nguồn biến môi trường và trạng thái tiến trình truyền vào.
/// Đảm bảo chặn CE12 (tổ tiên/thành phần là symlink/junction), giữ kiểm tra thư mục cấm,
/// và fail-closed khi `processes` trả `Err` cho các rule có `skip_if_running`.
pub fn resolve_rules_with<F>(
    rules: &[Rule],
    get_env: F,
    processes: Option<Result<&HashSet<String>, &ProcessQueryError>>,
) -> Vec<ResolvedRule>
where
    F: Fn(&str) -> Option<String>,
{
    let (forbidden_exact, forbidden_trees) =
        resolve_forbidden_lists_with(|k| get_env(k).map(PathBuf::from));

    rules
        .iter()
        .map(|rule| {
            resolve_one_rule(
                rule,
                &get_env,
                processes,
                &forbidden_exact,
                &forbidden_trees,
            )
        })
        .collect()
}

fn resolve_one_rule<F>(
    rule: &Rule,
    get_env: &F,
    processes: Option<Result<&HashSet<String>, &ProcessQueryError>>,
    forbidden_exact: &[PathBuf],
    forbidden_trees: &[PathBuf],
) -> ResolvedRule
where
    F: Fn(&str) -> Option<String>,
{
    let has_wildcard = rule.paths().iter().any(|p| has_wildcard_segment(p));

    if rule.requires_admin {
        return ResolvedRule {
            rule: rule.clone(),
            roots: Vec::new(),
            skipped_roots: Vec::new(),
            status: RuleStatus::Skipped(ADMIN_UNSUPPORTED_REASON.to_string()),
            has_wildcard,
        };
    }

    let mut expanded_patterns = Vec::with_capacity(rule.paths().len());
    let mut missing_vars = Vec::new();
    for raw in rule.paths() {
        let exp = expand_env_vars_with(raw, get_env);
        if !exp.missing.is_empty() {
            for var in exp.missing {
                if !missing_vars
                    .iter()
                    .any(|v: &String| v.eq_ignore_ascii_case(&var))
                {
                    missing_vars.push(var);
                }
            }
        } else {
            expanded_patterns.push(exp.expanded);
        }
    }

    if !missing_vars.is_empty() {
        let vars = missing_vars
            .iter()
            .map(|v| format!("%{v}%"))
            .collect::<Vec<_>>()
            .join(", ");
        let reason = format!("thiếu biến môi trường: {vars}");
        eprintln!("Cảnh báo: bỏ qua rule '{}' vì {reason}.", rule.id);
        return ResolvedRule {
            rule: rule.clone(),
            roots: Vec::new(),
            skipped_roots: Vec::new(),
            status: RuleStatus::Skipped(reason),
            has_wildcard,
        };
    }

    let mut roots = Vec::new();
    let mut seen_roots = HashSet::new();
    let mut skipped_roots = Vec::new();

    for pattern in &expanded_patterns {
        resolve_pattern(
            pattern,
            forbidden_exact,
            forbidden_trees,
            &mut roots,
            &mut seen_roots,
            &mut skipped_roots,
        );
    }

    let status = evaluate_process_status(rule, processes);

    ResolvedRule {
        rule: rule.clone(),
        roots,
        skipped_roots,
        status,
        has_wildcard: has_wildcard || expanded_patterns.iter().any(|p| has_wildcard_segment(p)),
    }
}

fn evaluate_process_status(
    rule: &Rule,
    processes: Option<Result<&HashSet<String>, &ProcessQueryError>>,
) -> RuleStatus {
    if !rule.has_process_condition() {
        return RuleStatus::Ok;
    }

    match processes {
        Some(Ok(running)) => {
            let matched = rule.matching_running_processes(running);
            if matched.is_empty() {
                RuleStatus::Ok
            } else {
                RuleStatus::ProcessRunning(matched)
            }
        }
        Some(Err(err)) => RuleStatus::ProcessCheckFailed(err.to_string()),
        None => RuleStatus::ProcessCheckFailed(
            "chưa có dữ liệu danh sách tiến trình để kiểm tra skip_if_running".to_string(),
        ),
    }
}

fn resolve_pattern(
    expanded: &str,
    forbidden_exact: &[PathBuf],
    forbidden_trees: &[PathBuf],
    roots: &mut Vec<PathBuf>,
    seen_roots: &mut HashSet<String>,
    skipped_roots: &mut Vec<SkippedRoot>,
) {
    let path = PathBuf::from(expanded);
    if !has_wildcard_segment(expanded) {
        resolve_concrete_root(
            &path,
            true,
            forbidden_exact,
            forbidden_trees,
            roots,
            seen_roots,
            skipped_roots,
        );
        return;
    }

    // Tách thành tiền tố trước dấu `*` đầu tiên và chuỗi các thành phần còn lại (bắt đầu từ `*`).
    let mut base = PathBuf::new();
    let mut tail_segments: Vec<String> = Vec::new();
    let mut seen_star = false;
    for comp in path.components() {
        if !seen_star {
            if let Component::Normal(part) = comp
                && part == "*"
            {
                seen_star = true;
                tail_segments.push("*".to_string());
                continue;
            }
            base.push(comp.as_os_str());
        } else if let Component::Normal(part) = comp {
            tail_segments.push(part.to_string_lossy().into_owned());
        }
    }

    // CE12: Kiểm tra toàn bộ tổ tiên trước wildcard bằng `symlink_metadata` TRƯỚC khi `read_dir` hoặc `canonicalize`.
    match check_ancestors_no_reparse(&base) {
        AncestorCheck::ExistsDir => {}
        AncestorCheck::NotFound | AncestorCheck::ExistsNotDir => return,
        AncestorCheck::ReparsePoint { component } => {
            skipped_roots.push(SkippedRoot {
                path,
                reason: format!(
                    "tổ tiên trước wildcard là symlink/junction: {}",
                    component.display()
                ),
            });
            return;
        }
        AncestorCheck::MetadataError { component, error } => {
            skipped_roots.push(SkippedRoot {
                path,
                reason: format!(
                    "không đọc được metadata của tổ tiên {}: {error}",
                    component.display()
                ),
            });
            return;
        }
    }

    // Kiểm tra lại danh sách thư mục cấm cho thư mục gốc của wildcard.
    match fs::canonicalize(&base) {
        Ok(canon_base) => {
            if is_forbidden(&canon_base, forbidden_exact, forbidden_trees) {
                skipped_roots.push(SkippedRoot {
                    path,
                    reason: format!("thư mục gốc wildcard thuộc thư mục cấm: {}", base.display()),
                });
                return;
            }
        }
        Err(err) => {
            skipped_roots.push(SkippedRoot {
                path,
                reason: format!(
                    "không thể chuẩn hóa thư mục gốc wildcard {}: {err}",
                    base.display()
                ),
            });
            return;
        }
    }

    expand_wildcard_segments(
        &base,
        &tail_segments,
        forbidden_exact,
        forbidden_trees,
        roots,
        seen_roots,
        skipped_roots,
    );
}

fn expand_wildcard_segments(
    current: &Path,
    remaining: &[String],
    forbidden_exact: &[PathBuf],
    forbidden_trees: &[PathBuf],
    roots: &mut Vec<PathBuf>,
    seen_roots: &mut HashSet<String>,
    skipped_roots: &mut Vec<SkippedRoot>,
) {
    let Some((head, rest)) = remaining.split_first() else {
        resolve_concrete_root(
            current,
            false,
            forbidden_exact,
            forbidden_trees,
            roots,
            seen_roots,
            skipped_roots,
        );
        return;
    };

    if head == "*" {
        let entries_iter = match fs::read_dir(current) {
            Ok(iter) => iter,
            Err(err) => {
                skipped_roots.push(SkippedRoot {
                    path: append_segments(current, remaining),
                    reason: format!(
                        "không thể duyệt thư mục wildcard {}: {err}",
                        current.display()
                    ),
                });
                return;
            }
        };

        let mut child_paths = Vec::new();
        for entry_res in entries_iter {
            match entry_res {
                Ok(entry) => child_paths.push(entry.path()),
                Err(err) => {
                    skipped_roots.push(SkippedRoot {
                        path: current.to_path_buf(),
                        reason: format!("lỗi khi đọc mục con trong {}: {err}", current.display()),
                    });
                }
            }
        }
        child_paths.sort();

        for child in child_paths {
            match fs::symlink_metadata(&child) {
                Ok(meta) => {
                    if is_reparse_or_symlink(&meta) {
                        skipped_roots.push(SkippedRoot {
                            path: append_segments(&child, rest),
                            reason: format!(
                                "bỏ qua thành phần wildcard là symlink/junction: {}",
                                child.display()
                            ),
                        });
                        continue;
                    }
                    if !meta.is_dir() {
                        continue;
                    }
                    expand_wildcard_segments(
                        &child,
                        rest,
                        forbidden_exact,
                        forbidden_trees,
                        roots,
                        seen_roots,
                        skipped_roots,
                    );
                }
                Err(err) if err.kind() == ErrorKind::NotFound => continue,
                Err(err) => {
                    skipped_roots.push(SkippedRoot {
                        path: append_segments(&child, rest),
                        reason: format!("không đọc được metadata tại {}: {err}", child.display()),
                    });
                }
            }
        }
    } else {
        let next = current.join(head);
        match fs::symlink_metadata(&next) {
            Ok(meta) => {
                if is_reparse_or_symlink(&meta) {
                    skipped_roots.push(SkippedRoot {
                        path: append_segments(&next, rest),
                        reason: format!(
                            "thành phần sau wildcard là symlink/junction: {}",
                            next.display()
                        ),
                    });
                    return;
                }
                if !meta.is_dir() {
                    return;
                }
                expand_wildcard_segments(
                    &next,
                    rest,
                    forbidden_exact,
                    forbidden_trees,
                    roots,
                    seen_roots,
                    skipped_roots,
                );
            }
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => {
                skipped_roots.push(SkippedRoot {
                    path: append_segments(&next, rest),
                    reason: format!("không đọc được metadata tại {}: {err}", next.display()),
                });
            }
        }
    }
}

fn append_segments(base: &Path, segments: &[String]) -> PathBuf {
    let mut out = base.to_path_buf();
    for seg in segments {
        out.push(seg);
    }
    out
}

/// Xác thực một root cụ thể bằng kiểm tra CE12 từ gốc xuống từng thành phần trước khi canonicalize,
/// rồi kiểm tra lại danh sách thư mục cấm trước khi đưa vào `roots`.
fn resolve_concrete_root(
    root: &Path,
    keep_if_not_found: bool,
    forbidden_exact: &[PathBuf],
    forbidden_trees: &[PathBuf],
    roots: &mut Vec<PathBuf>,
    seen_roots: &mut HashSet<String>,
    skipped_roots: &mut Vec<SkippedRoot>,
) {
    match check_ancestors_no_reparse(root) {
        AncestorCheck::ReparsePoint { component } => {
            skipped_roots.push(SkippedRoot {
                path: root.to_path_buf(),
                reason: format!(
                    "đường dẫn chứa symlink/junction tại: {}",
                    component.display()
                ),
            });
            return;
        }
        AncestorCheck::MetadataError { component, error } => {
            skipped_roots.push(SkippedRoot {
                path: root.to_path_buf(),
                reason: format!(
                    "không đọc được metadata tại {}: {error}",
                    component.display()
                ),
            });
            return;
        }
        AncestorCheck::NotFound => {
            if !keep_if_not_found {
                return;
            }
            match canonicalize_best_effort(root) {
                Ok(canon) if is_forbidden(&canon, forbidden_exact, forbidden_trees) => {
                    skipped_roots.push(SkippedRoot {
                        path: root.to_path_buf(),
                        reason: "đường dẫn thuộc hoặc là thư mục cha của thư mục cấm".to_string(),
                    });
                    return;
                }
                Ok(_) => {}
                Err(err) => {
                    skipped_roots.push(SkippedRoot {
                        path: root.to_path_buf(),
                        reason: format!("không thể kiểm tra thư mục cấm: {err}"),
                    });
                    return;
                }
            }
            push_unique_root(root, roots, seen_roots);
            return;
        }
        AncestorCheck::ExistsDir | AncestorCheck::ExistsNotDir => {}
    }

    match fs::canonicalize(root) {
        Ok(canon) => {
            if is_forbidden(&canon, forbidden_exact, forbidden_trees) {
                skipped_roots.push(SkippedRoot {
                    path: root.to_path_buf(),
                    reason: "đường dẫn thuộc hoặc là thư mục cha của thư mục cấm".to_string(),
                });
                return;
            }
            push_unique_root(root, roots, seen_roots);
        }
        Err(err) => {
            skipped_roots.push(SkippedRoot {
                path: root.to_path_buf(),
                reason: format!("không thể chuẩn hóa đường dẫn: {err}"),
            });
        }
    }
}

fn push_unique_root(root: &Path, roots: &mut Vec<PathBuf>, seen_roots: &mut HashSet<String>) {
    let key = root.to_string_lossy().to_ascii_lowercase();
    if seen_roots.insert(key) {
        roots.push(root.to_path_buf());
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::fs;
    use std::path::{Path, PathBuf};
    #[cfg(windows)]
    use std::process::Command;

    use proptest::prelude::*;
    use tempfile::TempDir;

    use super::{
        ADMIN_UNSUPPORTED_REASON, DEFAULT_RULES_TOML, Rule, RulePath, RuleStatus, RulesConfig,
        canonicalize_best_effort, expand_env_vars_with, filter_rules_by_id, parse_rules_str,
        resolve_rules_with, validate_config, validate_config_with,
    };
    use crate::delete::{is_forbidden, resolve_forbidden_lists_with};
    use crate::process::ProcessQueryError;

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

    fn test_env(key: &str) -> Option<String> {
        std::env::var(key).ok().filter(|v| !v.is_empty())
    }

    #[test]
    fn default_toml_parses_and_validates_successfully() {
        let cfg = parse_rules_str(DEFAULT_RULES_TOML).expect("default.toml phải parse được");
        assert_eq!(cfg.version, 1);
        assert_eq!(cfg.rule.len(), 5);
        validate_config(&cfg).expect("default.toml phải vượt qua validate");

        // Xác nhận 3 rule cũ giữ đúng giá trị v0.2
        assert_eq!(cfg.rule[0].id, "temp");
        assert!(cfg.rule[0].recursive);
        assert_eq!(cfg.rule[0].min_age_days, 1);

        assert_eq!(cfg.rule[1].id, "crash_dumps");
        assert!(cfg.rule[1].recursive);
        assert_eq!(cfg.rule[1].min_age_days, 0);

        assert_eq!(cfg.rule[2].id, "thumbcache");
        assert!(!cfg.rule[2].recursive);
        assert_eq!(cfg.rule[2].min_age_days, 0);
        assert_eq!(cfg.rule[2].file_prefix.as_deref(), Some("thumbcache_"));
        assert_eq!(cfg.rule[2].file_suffix.as_deref(), Some(".db"));

        // Xác nhận chrome_cache và edge_cache không đụng dữ liệu cá nhân
        for browser_id in ["chrome_cache", "edge_cache"] {
            let rule = cfg
                .rule
                .iter()
                .find(|r| r.id == browser_id)
                .expect("phải có rule trình duyệt");
            assert_eq!(rule.paths().len(), 3);
            for p in rule.paths() {
                let lower = p.to_ascii_lowercase();
                for forbidden_data in [
                    "cookies",
                    "history",
                    "login data",
                    "local storage",
                    "indexeddb",
                ] {
                    assert!(
                        !lower.contains(forbidden_data),
                        "rule {browser_id} không được chứa {forbidden_data}: {p}"
                    );
                }
            }
        }
    }

    #[test]
    fn unknown_field_is_rejected_by_serde() {
        let toml_str = r#"
version = 1

[[rule]]
id = "demo"
name = "Demo"
path = '%TEMP%'
unknown_field = 123
"#;
        let err = parse_rules_str(toml_str).expect_err("field lạ phải bị serde từ chối");
        let msg = format!("{err:#}");
        assert!(
            msg.contains("unknown_field"),
            "thông báo lỗi phải nêu tên field lạ: {msg}"
        );
    }

    #[test]
    fn wrong_version_is_rejected() {
        let toml_str = r#"
version = 2

[[rule]]
id = "demo"
name = "Demo"
path = '%TEMP%'
"#;
        let cfg = parse_rules_str(toml_str).expect("parse được");
        let errs = validate_config_with(&cfg, test_env).expect_err("version != 1 phải báo lỗi");
        assert!(errs.iter().any(|e| e.contains("version = 2")));
    }

    #[test]
    fn duplicate_and_invalid_ids_are_rejected() {
        let toml_str = r#"
version = 1

[[rule]]
id = "dup_id"
name = "Rule 1"
path = '%TEMP%'

[[rule]]
id = "dup_id"
name = "Rule 2"
path = '%TEMP%'

[[rule]]
id = "Bad-ID"
name = "Rule 3"
path = '%TEMP%'
"#;
        let cfg = parse_rules_str(toml_str).expect("parse được");
        let errs = validate_config_with(&cfg, test_env).expect_err("phải báo hết lỗi id");
        assert!(
            errs.iter()
                .any(|e| e.contains("dup_id") && e.contains("trùng")),
            "phải báo lỗi id trùng: {errs:?}"
        );
        assert!(
            errs.iter()
                .any(|e| e.contains("Bad-ID") && e.contains("không hợp lệ")),
            "phải báo lỗi ký tự id không hợp lệ: {errs:?}"
        );
    }

    #[test]
    fn relative_path_and_parent_dir_are_rejected_together() {
        let toml_str = r#"
version = 1

[[rule]]
id = "rel_rule"
name = "Relative"
path = 'relative\cache'

[[rule]]
id = "dotdot_rule"
name = "DotDot"
path = '%TEMP%\..\CrashDumps'

[[rule]]
id = "empty_path"
name = "Empty"
path = ''
"#;
        let cfg = parse_rules_str(toml_str).expect("parse được");
        let errs = validate_config_with(&cfg, test_env).expect_err("phải báo hết cả 3 lỗi");
        assert!(
            errs.iter()
                .any(|e| e.contains("rel_rule") && e.contains("tuyệt đối")),
            "thiếu lỗi path tương đối: {errs:?}"
        );
        assert!(
            errs.iter()
                .any(|e| e.contains("dotdot_rule") && e.contains("..")),
            "thiếu lỗi path chứa '..': {errs:?}"
        );
        assert!(
            errs.iter()
                .any(|e| e.contains("empty_path") && e.contains("trống")),
            "thiếu lỗi path rỗng: {errs:?}"
        );
    }

    #[test]
    fn forbidden_paths_userprofile_and_drive_root_are_rejected() {
        let toml_str = r#"
version = 1

[[rule]]
id = "bad_profile"
name = "UserProfile"
path = '%USERPROFILE%'

[[rule]]
id = "bad_root"
name = "DriveRoot"
path = 'C:\'

[[rule]]
id = "bad_ancestor"
name = "AppDataAncestor"
path = '%USERPROFILE%\AppData'
"#;
        let cfg = parse_rules_str(toml_str).expect("parse được");
        let errs = validate_config_with(&cfg, test_env).expect_err("phải chặn tất cả thư mục cấm");
        assert!(
            errs.iter()
                .any(|e| e.contains("bad_profile") && e.contains("cấm")),
            "phải chặn %USERPROFILE%: {errs:?}"
        );
        assert!(
            errs.iter()
                .any(|e| e.contains("bad_root") && e.contains("cấm")),
            "phải chặn C:\\: {errs:?}"
        );
        assert!(
            errs.iter()
                .any(|e| e.contains("bad_ancestor") && e.contains("cấm")),
            "phải chặn tổ tiên của LOCALAPPDATA (CE11): {errs:?}"
        );
    }

    #[test]
    fn nonexistent_path_under_forbidden_tree_and_valid_nonexistent_path() {
        let sandbox = TempDir::new().expect("tạo sandbox");
        let fake_profile = sandbox.path().join("LongUserProfileName");
        let fake_docs = fake_profile.join("Documents");
        let fake_local = fake_profile.join("AppData").join("Local");
        fs::create_dir_all(&fake_docs).expect("tạo Documents giả");
        fs::create_dir_all(&fake_local).expect("tạo Local giả");

        // Thử lấy tên ngắn 8.3 của fake_profile (CE6) nếu ổ đĩa hỗ trợ, ngược lại dùng tên dài.
        let mut profile_for_rule = fake_profile.clone();
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;

            let raw_cmd = format!(
                r#"/C for %I in ("{}") do @echo %~sI"#,
                fake_profile.display()
            );
            if let Ok(out) = Command::new("cmd").raw_arg(&raw_cmd).output() {
                let short = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !short.is_empty() && Path::new(&short).exists() {
                    profile_for_rule = PathBuf::from(short);
                }
            }
        }

        let forbidden_nonexistent = profile_for_rule
            .join("Documents")
            .join("NeverCreatedSubdir")
            .join("Cache");
        let allowed_nonexistent = fake_local.join("UninstalledBrowser").join("Cache");

        let cfg = RulesConfig {
            version: 1,
            rule: vec![
                Rule {
                    id: "bad_future_doc".to_string(),
                    name: "Bad future doc".to_string(),
                    path: RulePath::Single(forbidden_nonexistent.to_string_lossy().into_owned()),
                    recursive: true,
                    min_age_days: 0,
                    file_prefix: None,
                    file_suffix: None,
                    skip_if_running: Vec::new(),
                    requires_admin: false,
                },
                Rule {
                    id: "ok_future_cache".to_string(),
                    name: "Ok future cache".to_string(),
                    path: RulePath::Single(allowed_nonexistent.to_string_lossy().into_owned()),
                    recursive: true,
                    min_age_days: 0,
                    file_prefix: None,
                    file_suffix: None,
                    skip_if_running: Vec::new(),
                    requires_admin: false,
                },
            ],
        };

        let env_fn = |k: &str| match k {
            "USERPROFILE" => Some(fake_profile.to_string_lossy().into_owned()),
            "LOCALAPPDATA" => Some(fake_local.to_string_lossy().into_owned()),
            _ => None,
        };

        let errs = validate_config_with(&cfg, env_fn)
            .expect_err("path chưa tồn tại bên trong Documents phải bị chặn");
        assert!(
            errs.iter()
                .any(|e| e.contains("bad_future_doc") && e.contains("cấm")),
            "phải chặn bad_future_doc: {errs:?}"
        );
        assert!(
            !errs.iter().any(|e| e.contains("ok_future_cache")),
            "ok_future_cache hợp lệ không được báo lỗi: {errs:?}"
        );
    }

    #[test]
    fn expand_env_vars_existing_and_missing() {
        let env_fn = |k: &str| match k {
            "LOCALAPPDATA" => Some(r"C:\Users\demo\AppData\Local".to_string()),
            "APP" => Some("MyApp".to_string()),
            _ => None,
        };

        let ok = expand_env_vars_with(r"%LOCALAPPDATA%\%APP%\Cache", env_fn);
        assert_eq!(ok.expanded, r"C:\Users\demo\AppData\Local\MyApp\Cache");
        assert!(ok.missing.is_empty());

        let miss = expand_env_vars_with(r"%DOES_NOT_EXIST%\Cache\%ALSO_MISSING%", env_fn);
        assert_eq!(miss.missing, vec!["DOES_NOT_EXIST", "ALSO_MISSING"]);

        // Khi resolve rule thiếu biến môi trường: bị bỏ qua kèm lý do, không panic.
        let rule = Rule {
            id: "missing_env_rule".to_string(),
            name: "Missing Env".to_string(),
            path: RulePath::Single(r"%DOES_NOT_EXIST%\Cache".to_string()),
            recursive: true,
            min_age_days: 0,
            file_prefix: None,
            file_suffix: None,
            skip_if_running: Vec::new(),
            requires_admin: false,
        };
        let resolved = resolve_rules_with(&[rule], env_fn, None);
        assert_eq!(resolved.len(), 1);
        assert!(resolved[0].roots.is_empty());
        assert!(matches!(
            resolved[0].status,
            RuleStatus::Skipped(ref msg) if msg.contains("DOES_NOT_EXIST")
        ));
    }

    #[cfg(windows)]
    #[test]
    fn wildcard_expands_real_profiles_and_skips_junction_evil() {
        let base = TempDir::new().expect("tạo tempdir chính");
        let outside = TempDir::new().expect("tạo tempdir ngoài");

        let default_cache = base.path().join("Default").join("Cache").join("Cache_Data");
        let profile1_cache = base
            .path()
            .join("Profile 1")
            .join("Cache")
            .join("Cache_Data");
        fs::create_dir_all(&default_cache).expect("tạo Default cache");
        fs::create_dir_all(&profile1_cache).expect("tạo Profile 1 cache");

        let outside_cache = outside.path().join("Cache").join("Cache_Data");
        fs::create_dir_all(&outside_cache).expect("tạo cache ngoài");
        fs::write(outside_cache.join("secret.dat"), b"keep").expect("ghi file ngoài");

        let evil_junction = base.path().join("Evil");
        create_junction(&evil_junction, outside.path());

        let pattern = format!(r"{}\*\Cache\Cache_Data", base.path().display());
        let rule = Rule {
            id: "browser_test".to_string(),
            name: "Browser Test".to_string(),
            path: RulePath::Single(pattern),
            recursive: true,
            min_age_days: 0,
            file_prefix: None,
            file_suffix: None,
            skip_if_running: Vec::new(),
            requires_admin: false,
        };

        let resolved = resolve_rules_with(&[rule], test_env, None);
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].status, RuleStatus::Ok);
        assert_eq!(resolved[0].roots, vec![default_cache, profile1_cache]);
        assert!(
            !resolved[0]
                .roots
                .iter()
                .any(|p| p.to_string_lossy().contains("Evil")),
            "không được mở rộng vào junction Evil"
        );
        assert!(
            resolved[0]
                .skipped_roots
                .iter()
                .any(|s| s.path.to_string_lossy().contains("Evil")
                    && s.reason.contains("symlink/junction")),
            "phải báo rõ root Evil bị bỏ qua kèm lý do: {:?}",
            resolved[0].skipped_roots
        );
    }

    #[cfg(windows)]
    #[test]
    fn ce12_skips_root_when_ancestor_before_or_after_wildcard_or_direct_is_junction() {
        let base = TempDir::new().expect("tạo tempdir chính");
        let outside = TempDir::new().expect("tạo tempdir ngoài");

        // Chuẩn bị dữ liệu ngoài để đảm bảo không bao giờ bị mở rộng tới
        let outside_nested = outside
            .path()
            .join("Default")
            .join("Cache")
            .join("Cache_Data");
        fs::create_dir_all(&outside_nested).expect("tạo thư mục ngoài");
        fs::write(outside_nested.join("important.bin"), b"secret").expect("ghi file ngoài");

        // Trường hợp 1: Tổ tiên trước wildcard là junction
        let pre_wildcard_junction = base.path().join("user_data_link");
        create_junction(&pre_wildcard_junction, outside.path());

        // Trường hợp 2: Thành phần sau wildcard là junction
        let post_base = base.path().join("real_user_data");
        let real_profile = post_base.join("Default");
        fs::create_dir_all(&real_profile).expect("tạo profile thật");
        let post_wildcard_junction = real_profile.join("Cache");
        create_junction(
            &post_wildcard_junction,
            &outside.path().join("Default").join("Cache"),
        );

        // Trường hợp 3: Đường dẫn không wildcard có tổ tiên là junction
        let direct_ancestor_junction = base.path().join("app_link");
        create_junction(&direct_ancestor_junction, outside.path());

        let rules = vec![
            Rule {
                id: "pre_wild".to_string(),
                name: "Pre Wildcard Junction".to_string(),
                path: RulePath::Single(format!(
                    r"{}\*\Cache\Cache_Data",
                    pre_wildcard_junction.display()
                )),
                recursive: true,
                min_age_days: 0,
                file_prefix: None,
                file_suffix: None,
                skip_if_running: Vec::new(),
                requires_admin: false,
            },
            Rule {
                id: "post_wild".to_string(),
                name: "Post Wildcard Junction".to_string(),
                path: RulePath::Single(format!(r"{}\*\Cache\Cache_Data", post_base.display())),
                recursive: true,
                min_age_days: 0,
                file_prefix: None,
                file_suffix: None,
                skip_if_running: Vec::new(),
                requires_admin: false,
            },
            Rule {
                id: "direct_anc".to_string(),
                name: "Direct Ancestor Junction".to_string(),
                path: RulePath::Single(format!(
                    r"{}\Default\Cache\Cache_Data",
                    direct_ancestor_junction.display()
                )),
                recursive: true,
                min_age_days: 0,
                file_prefix: None,
                file_suffix: None,
                skip_if_running: Vec::new(),
                requires_admin: false,
            },
        ];

        let resolved = resolve_rules_with(&rules, test_env, None);
        for item in &resolved {
            assert!(
                item.roots.is_empty(),
                "rule '{}' phải bị chặn CE12 và không trả root nào, nhận: {:?}",
                item.rule.id,
                item.roots
            );
            assert!(
                !item.skipped_roots.is_empty(),
                "rule '{}' phải báo rõ root bị bỏ qua và lý do CE12",
                item.rule.id
            );
            assert!(
                item.skipped_roots[0].reason.contains("symlink/junction"),
                "lý do CE12 phải rõ ràng: {:?}",
                item.skipped_roots[0]
            );
        }
    }

    #[test]
    fn invalid_wildcards_pro_star_and_double_star_are_rejected() {
        let toml_str = r#"
version = 1

[[rule]]
id = "bad_prefix_star"
name = "Pro*"
path = '%LOCALAPPDATA%\Google\Chrome\User Data\Pro*\Cache'

[[rule]]
id = "bad_double_star"
name = "DoubleStar"
path = '%LOCALAPPDATA%\Google\Chrome\User Data\**\Cache'
"#;
        let cfg = parse_rules_str(toml_str).expect("parse được");
        let errs = validate_config_with(&cfg, test_env).expect_err("Pro* và ** phải bị từ chối");
        assert!(
            errs.iter()
                .any(|e| e.contains("bad_prefix_star") && e.contains("Pro*")),
            "phải từ chối Pro*: {errs:?}"
        );
        assert!(
            errs.iter()
                .any(|e| e.contains("bad_double_star") && e.contains("**")),
            "phải từ chối **: {errs:?}"
        );
    }

    #[test]
    fn skip_if_running_filters_case_insensitively_and_fail_closed_on_error() {
        let cfg = parse_rules_str(DEFAULT_RULES_TOML).expect("parse default.toml");

        // Khi CHROME.EXE đang chạy -> chrome_cache bị đánh dấu ProcessRunning, edge_cache và temp là Ok
        let with_chrome = HashSet::from(["CHROME.EXE".to_string(), "explorer.exe".to_string()]);
        let resolved_with_chrome = resolve_rules_with(&cfg.rule, test_env, Some(Ok(&with_chrome)));
        let chrome_item = resolved_with_chrome
            .iter()
            .find(|r| r.rule.id == "chrome_cache")
            .expect("phải có chrome_cache");
        assert_eq!(
            chrome_item.status,
            RuleStatus::ProcessRunning(vec!["chrome.exe".to_string()])
        );
        let edge_item = resolved_with_chrome
            .iter()
            .find(|r| r.rule.id == "edge_cache")
            .expect("phải có edge_cache");
        assert_eq!(edge_item.status, RuleStatus::Ok);
        let temp_item = resolved_with_chrome
            .iter()
            .find(|r| r.rule.id == "temp")
            .expect("phải có temp");
        assert_eq!(temp_item.status, RuleStatus::Ok);

        // Khi không có CHROME.EXE -> chrome_cache chạy bình thường (RuleStatus::Ok)
        let without_chrome = HashSet::from(["explorer.exe".to_string()]);
        let resolved_without_chrome =
            resolve_rules_with(&cfg.rule, test_env, Some(Ok(&without_chrome)));
        let chrome_ok = resolved_without_chrome
            .iter()
            .find(|r| r.rule.id == "chrome_cache")
            .expect("phải có chrome_cache");
        assert_eq!(chrome_ok.status, RuleStatus::Ok);

        // Fail-closed khi truy vấn tasklist thất bại:
        // mọi rule có skip_if_running (chrome_cache, edge_cache) bị đánh dấu ProcessCheckFailed,
        // còn temp / crash_dumps / thumbcache vẫn là Ok.
        let err = ProcessQueryError::NonZeroExit {
            code: Some(1),
            stderr: "access denied".to_string(),
        };
        let resolved = resolve_rules_with(&cfg.rule, test_env, Some(Err(&err)));
        for item in &resolved {
            if item.rule.has_process_condition() {
                assert!(
                    matches!(item.status, RuleStatus::ProcessCheckFailed(_)),
                    "rule '{}' có skip_if_running phải fail-closed khi tasklist lỗi: {:?}",
                    item.rule.id,
                    item.status
                );
            } else {
                assert_eq!(
                    item.status,
                    RuleStatus::Ok,
                    "rule '{}' không có skip_if_running vẫn phải chạy bình thường",
                    item.rule.id
                );
            }
        }
    }

    #[test]
    fn metadata_error_is_never_treated_as_safe_or_not_found() {
        let perm_err = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "access denied");
        let res = super::classify_component_metadata(
            PathBuf::from(r"C:\locked_dir"),
            false,
            Err(perm_err),
        );
        assert!(matches!(
            res,
            Some(super::AncestorCheck::MetadataError { ref component, .. })
                if component == Path::new(r"C:\locked_dir")
        ));

        let not_found = std::io::Error::new(std::io::ErrorKind::NotFound, "not found");
        let res_nf = super::classify_component_metadata(
            PathBuf::from(r"C:\missing_dir"),
            true,
            Err(not_found),
        );
        assert_eq!(res_nf, Some(super::AncestorCheck::NotFound));
    }

    #[test]
    fn validate_fails_closed_on_metadata_error_with_clear_diagnostics() {
        let cfg = RulesConfig {
            version: 1,
            rule: vec![Rule {
                id: "locked_rule".to_string(),
                name: "Locked".to_string(),
                path: RulePath::Single(r"C:\locked_parent\cache".to_string()),
                recursive: true,
                min_age_days: 0,
                file_prefix: None,
                file_suffix: None,
                skip_if_running: Vec::new(),
                requires_admin: false,
            }],
        };

        let errs = super::validate_config_with_meta(
            &cfg,
            |_| None,
            |p| {
                if p == Path::new(r"C:\locked_parent") {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "access denied",
                    ))
                } else {
                    fs::symlink_metadata(p)
                }
            },
        )
        .expect_err("lỗi đọc metadata trong validate phải fail-closed");

        assert!(
            errs.iter().any(|e| e.contains("locked_rule")
                && e.contains("locked_parent")
                && e.contains("metadata")),
            "thông báo lỗi phải nêu rõ rule id, thành phần lỗi và lý do metadata: {errs:?}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn validate_does_not_canonicalize_through_reparse_and_keeps_forbidden_on_clean_ancestors() {
        let sandbox = TempDir::new().expect("tạo sandbox");
        let fake_profile = sandbox.path().join("Profile");
        let fake_docs = fake_profile.join("Documents");
        let fake_local = fake_profile.join("AppData").join("Local");
        fs::create_dir_all(&fake_docs).expect("tạo Documents giả");
        fs::create_dir_all(&fake_local).expect("tạo Local giả");

        // Junction nằm ngoài cây cấm nhưng trỏ VÀO Documents (cây cấm):
        // validate không được canonicalize xuyên qua junction này; khâu resolve sẽ bỏ qua theo CE12.
        let outside_junction = fake_local.join("link_to_docs");
        create_junction(&outside_junction, &fake_docs);

        // Junction tiền tố trước wildcard trỏ vào Documents:
        let wildcard_junction = fake_local.join("wild_link_to_docs");
        create_junction(&wildcard_junction, &fake_docs);

        // Junction nằm BÊN TRONG cây cấm Documents: tổ tiên sạch đã là Documents -> validate vẫn phải chặn!
        let safe_target = sandbox.path().join("SafeTarget");
        fs::create_dir_all(&safe_target).expect("tạo SafeTarget");
        let junction_inside_forbidden = fake_docs.join("link_inside_docs");
        create_junction(&junction_inside_forbidden, &safe_target);

        let env_fn = |k: &str| match k {
            "USERPROFILE" => Some(fake_profile.to_string_lossy().into_owned()),
            "LOCALAPPDATA" => Some(fake_local.to_string_lossy().into_owned()),
            _ => None,
        };

        let cfg_reparse_only = RulesConfig {
            version: 1,
            rule: vec![
                Rule {
                    id: "direct_reparse".to_string(),
                    name: "Direct Reparse".to_string(),
                    path: RulePath::Single(
                        outside_junction
                            .join("SubCache")
                            .to_string_lossy()
                            .into_owned(),
                    ),
                    recursive: true,
                    min_age_days: 0,
                    file_prefix: None,
                    file_suffix: None,
                    skip_if_running: Vec::new(),
                    requires_admin: false,
                },
                Rule {
                    id: "wild_reparse".to_string(),
                    name: "Wildcard Reparse".to_string(),
                    path: RulePath::Single(format!(r"{}\*\Cache", wildcard_junction.display())),
                    recursive: true,
                    min_age_days: 0,
                    file_prefix: None,
                    file_suffix: None,
                    skip_if_running: Vec::new(),
                    requires_admin: false,
                },
            ],
        };

        // 1. validate không canonicalize xuyên qua junction (nên không nhảy sang Documents),
        //    để khâu resolve bỏ qua và báo lý do CE12 rõ ràng.
        validate_config_with(&cfg_reparse_only, env_fn)
            .expect("validate không được chuẩn hóa xuyên qua junction");
        let resolved = resolve_rules_with(&cfg_reparse_only.rule, env_fn, None);
        for item in &resolved {
            assert!(
                item.roots.is_empty(),
                "resolve phải bỏ qua root dính reparse của '{}'",
                item.rule.id
            );
            assert!(
                item.skipped_roots
                    .iter()
                    .any(|sr| sr.reason.contains("symlink/junction")),
                "resolve phải báo lý do symlink/junction cho '{}': {:?}",
                item.rule.id,
                item.skipped_roots
            );
        }

        // 2. Đường dẫn có tổ tiên sạch ĐÃ nằm trong Documents vẫn bị validate từ chối là thư mục cấm.
        let cfg_inside_forbidden = RulesConfig {
            version: 1,
            rule: vec![Rule {
                id: "inside_docs_link".to_string(),
                name: "Inside Docs Link".to_string(),
                path: RulePath::Single(
                    junction_inside_forbidden
                        .join("Cache")
                        .to_string_lossy()
                        .into_owned(),
                ),
                recursive: true,
                min_age_days: 0,
                file_prefix: None,
                file_suffix: None,
                skip_if_running: Vec::new(),
                requires_admin: false,
            }],
        };
        let errs = validate_config_with(&cfg_inside_forbidden, env_fn)
            .expect_err("junction nằm trong cây cấm Documents vẫn phải bị validate từ chối");
        assert!(
            errs.iter()
                .any(|e| e.contains("inside_docs_link") && e.contains("cấm")),
            "phải báo lỗi thư mục cấm cho inside_docs_link: {errs:?}"
        );
    }

    #[test]
    fn requires_admin_rule_validates_and_resolves_as_skipped() {
        let toml_str = r#"
version = 1

[[rule]]
id = "admin_demo"
name = "Admin Demo"
path = '%TEMP%'
requires_admin = true
"#;
        let cfg = parse_rules_str(toml_str).expect("parse được");
        validate_config_with(&cfg, test_env).expect("requires_admin vẫn phải pass validate");

        let resolved = resolve_rules_with(&cfg.rule, test_env, None);
        assert_eq!(resolved.len(), 1);
        assert_eq!(
            resolved[0].status,
            RuleStatus::Skipped(ADMIN_UNSUPPORTED_REASON.to_string())
        );
        assert!(resolved[0].roots.is_empty());
    }

    #[test]
    fn filter_rules_by_id_handles_found_and_unknown_ids() {
        let cfg = parse_rules_str(DEFAULT_RULES_TOML).expect("parse default.toml");
        let only_edge =
            filter_rules_by_id(cfg.rule.clone(), Some("edge_cache")).expect("tìm thấy edge_cache");
        assert_eq!(only_edge.len(), 1);
        assert_eq!(only_edge[0].id, "edge_cache");

        let err = filter_rules_by_id(cfg.rule, Some("does_not_exist"))
            .expect_err("id không tồn tại phải báo lỗi");
        let msg = format!("{err:#}");
        assert!(msg.contains("does_not_exist"));
        assert!(msg.contains("chrome_cache"));
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(48))]

        /// Bất biến I11: mọi config vượt qua `validate_config_with` đều không có rule nào trỏ vào
        /// hoặc là cha của thư mục cấm, và mọi thành phần chứa `*` đều đứng nguyên thành phần `"*"`.
        #[test]
        fn prop_i11_valid_config_has_no_forbidden_path_or_bad_wildcard(
            seg1 in prop::sample::select(vec![
                "Documents", "Desktop", "AppData", "Cache", "Temp", "*", "**", "Pro*", "a*b", ".."
            ]),
            seg2 in prop::sample::select(vec![
                "", "Local", "Sub", "Cache", "*", "X*", ".."
            ]),
            use_root_drive in any::<bool>(),
            use_profile_base in any::<bool>(),
        ) {
            let sandbox = TempDir::new().expect("tạo sandbox proptest");
            let fake_profile = sandbox.path().join("User");
            let fake_docs = fake_profile.join("Documents");
            let fake_local = fake_profile.join("AppData").join("Local");
            fs::create_dir_all(&fake_docs).expect("tạo docs");
            fs::create_dir_all(&fake_local).expect("tạo local");

            let raw_path = if use_root_drive {
                if seg2.is_empty() {
                    format!(r"C:\{seg1}")
                } else {
                    format!(r"C:\{seg1}\{seg2}")
                }
            } else if use_profile_base {
                if seg2.is_empty() {
                    format!(r"%USERPROFILE%\{seg1}")
                } else {
                    format!(r"%USERPROFILE%\{seg1}\{seg2}")
                }
            } else if seg2.is_empty() {
                format!(r"%LOCALAPPDATA%\{seg1}")
            } else {
                format!(r"%LOCALAPPDATA%\{seg1}\{seg2}")
            };

            let cfg = RulesConfig {
                version: 1,
                rule: vec![Rule {
                    id: "gen_rule".to_string(),
                    name: "Generated".to_string(),
                    path: RulePath::Single(raw_path.clone()),
                    recursive: true,
                    min_age_days: 0,
                    file_prefix: None,
                    file_suffix: None,
                    skip_if_running: Vec::new(),
                    requires_admin: false,
                }],
            };

            let env_fn = |k: &str| match k {
                "USERPROFILE" => Some(fake_profile.to_string_lossy().into_owned()),
                "LOCALAPPDATA" => Some(fake_local.to_string_lossy().into_owned()),
                _ => None,
            };

            if validate_config_with(&cfg, env_fn).is_ok() {
                let exp = expand_env_vars_with(&raw_path, env_fn);
                prop_assert!(exp.missing.is_empty());
                for seg in exp.expanded.split(['\\', '/']).filter(|s| !s.is_empty()) {
                    prop_assert_ne!(seg, "..");
                    if seg.contains('*') {
                        prop_assert_eq!(seg, "*");
                    }
                }
                let (exact, trees) =
                    resolve_forbidden_lists_with(|k| env_fn(k).map(PathBuf::from));
                let check_path = if exp.expanded.contains('*') {
                    super::prefix_before_first_wildcard(Path::new(&exp.expanded))
                } else {
                    PathBuf::from(&exp.expanded)
                };
                let canon = canonicalize_best_effort(&check_path).expect("canonicalize best effort");
                prop_assert!(!is_forbidden(&canon, &exact, &trees));
            }
        }
    }
}
