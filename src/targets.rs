use std::env;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Filter {
    All,
    FileNamePrefixSuffix { prefix: String, suffix: String },
}

impl Filter {
    /// Kiểm tra tên file có khớp bộ lọc hay không (không phân biệt hoa/thường theo ASCII).
    pub fn matches(&self, file_name: &str) -> bool {
        match self {
            Filter::All => true,
            Filter::FileNamePrefixSuffix { prefix, suffix } => {
                let Some(min_len) = prefix.len().checked_add(suffix.len()) else {
                    return false;
                };
                if file_name.len() < min_len {
                    return false;
                }

                let starts_with_prefix = file_name
                    .get(..prefix.len())
                    .is_some_and(|head| head.eq_ignore_ascii_case(prefix));

                let suffix_start = file_name.len() - suffix.len();
                let ends_with_suffix = file_name
                    .get(suffix_start..)
                    .is_some_and(|tail| tail.eq_ignore_ascii_case(suffix));

                starts_with_prefix && ends_with_suffix
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct Target {
    pub id: String,
    pub name: String,
    pub root: PathBuf,
    pub filter: Filter,
    pub recursive: bool,
    pub default_older_than_days: u64,
}

fn read_env_path(var_name: &str) -> Option<PathBuf> {
    env::var_os(var_name)
        .filter(|val| !val.is_empty())
        .map(PathBuf::from)
}

/// Tạo danh sách các mục quét mặc định từ biến môi trường Windows.
/// Nếu thiếu biến môi trường nào thì cảnh báo ra stderr và bỏ qua mục tương ứng.
pub fn default_targets() -> Vec<Target> {
    let mut targets = Vec::new();

    match read_env_path("TEMP") {
        Some(temp_dir) => {
            targets.push(Target {
                id: "temp".to_string(),
                name: "Temp".to_string(),
                root: temp_dir,
                filter: Filter::All,
                recursive: true,
                default_older_than_days: 1,
            });
        }
        None => {
            eprintln!("Cảnh báo: thiếu biến môi trường TEMP, bỏ qua mục 'temp'.");
        }
    }

    match read_env_path("LOCALAPPDATA") {
        Some(local_app_data) => {
            targets.push(Target {
                id: "crash_dumps".to_string(),
                name: "Crash Dumps".to_string(),
                root: local_app_data.join("CrashDumps"),
                filter: Filter::All,
                recursive: true,
                default_older_than_days: 0,
            });
            targets.push(Target {
                id: "thumbcache".to_string(),
                name: "Thumbnail Cache".to_string(),
                root: local_app_data
                    .join("Microsoft")
                    .join("Windows")
                    .join("Explorer"),
                filter: Filter::FileNamePrefixSuffix {
                    prefix: "thumbcache_".to_string(),
                    suffix: ".db".to_string(),
                },
                recursive: false,
                default_older_than_days: 0,
            });
        }
        None => {
            eprintln!(
                "Cảnh báo: thiếu biến môi trường LOCALAPPDATA, bỏ qua mục 'crash_dumps' và 'thumbcache'."
            );
        }
    }

    targets
}

/// Lọc danh sách mục tiêu theo `--only` nếu có. Trả lỗi rõ ràng nếu `id` không tồn tại.
pub fn filter_targets(targets: Vec<Target>, only: Option<&str>) -> anyhow::Result<Vec<Target>> {
    let Some(only_id) = only else {
        return Ok(targets);
    };

    let available: Vec<String> = targets.iter().map(|t| t.id.clone()).collect();
    let matched: Vec<Target> = targets.into_iter().filter(|t| t.id == only_id).collect();
    if matched.is_empty() {
        anyhow::bail!(
            "Không tìm thấy mục '{}'. Các mục hợp lệ: {}",
            only_id,
            available.join(", ")
        );
    }
    Ok(matched)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::Filter;

    /// Hàm đối chiếu độc lập theo byte (không phân biệt hoa/thường theo ASCII).
    fn reference_matches(name: &str, prefix: &str, suffix: &str) -> bool {
        let nb = name.as_bytes();
        let pb = prefix.as_bytes();
        let sb = suffix.as_bytes();

        let Some(min_len) = pb.len().checked_add(sb.len()) else {
            return false;
        };
        if nb.len() < min_len {
            return false;
        }

        let starts = nb[..pb.len()]
            .iter()
            .zip(pb.iter())
            .all(|(a, b)| a.eq_ignore_ascii_case(b));
        let ends = nb[nb.len() - sb.len()..]
            .iter()
            .zip(sb.iter())
            .all(|(a, b)| a.eq_ignore_ascii_case(b));

        starts && ends
    }

    #[test]
    fn filter_matches_unit_tests() {
        assert!(Filter::All.matches("anything.txt"));
        assert!(Filter::All.matches(""));
        assert!(Filter::All.matches("tập_tin_🦀.db"));

        let thumb = Filter::FileNamePrefixSuffix {
            prefix: "thumbcache_".to_string(),
            suffix: ".db".to_string(),
        };
        assert!(thumb.matches("thumbcache_32.db"));
        assert!(thumb.matches("thumbcache_256.db"));
        assert!(thumb.matches("thumbcache_.db"));
        assert!(thumb.matches("THUMBCACHE_96.DB"));
        assert!(thumb.matches("ThumbCache_1024.Db"));

        assert!(!thumb.matches("iconcache_32.db"));
        assert!(!thumb.matches("thumbcache_32.tmp"));
        assert!(!thumb.matches("thumbcache_32"));
        assert!(!thumb.matches("thumbcache_.d"));

        // Tránh khớp khi prefix và suffix chồng lấn lên nhau
        let overlap = Filter::FileNamePrefixSuffix {
            prefix: "ab".to_string(),
            suffix: "bc".to_string(),
        };
        assert!(!overlap.matches("abc"));
        assert!(overlap.matches("abbc"));
        assert!(overlap.matches("ABxyzBC"));

        // Ký tự UTF-8 nhiều byte nằm ngay ranh giới prefix/suffix không được panic
        let short = Filter::FileNamePrefixSuffix {
            prefix: "a".to_string(),
            suffix: "b".to_string(),
        };
        assert!(!short.matches("é"));
        assert!(!short.matches("éé"));
        assert!(!short.matches("🦀"));
        assert!(thumb.matches("thumbcache_🦀_đ.db"));
    }

    proptest! {
        #[test]
        fn prop_filter_all_matches_any_string(name in any::<String>()) {
            prop_assert!(Filter::All.matches(&name));
        }

        #[test]
        fn prop_filter_matches_any_unicode_and_never_panics(
            name in any::<String>(),
            prefix in any::<String>(),
            suffix in any::<String>(),
        ) {
            let filter = Filter::FileNamePrefixSuffix {
                prefix: prefix.clone(),
                suffix: suffix.clone(),
            };
            let actual = filter.matches(&name);
            let expected = reference_matches(&name, &prefix, &suffix);
            prop_assert_eq!(actual, expected);
        }

        #[test]
        fn prop_filter_matches_constructed_and_multibyte_boundaries(
            prefix in "[a-zA-Z0-9_éđ🦀]{0,6}",
            middle in "[a-zA-Z0-9_éđ日本語🦀]{0,8}",
            suffix in "[a-zA-Z0-9_.éđ🦀]{0,6}",
            upper_prefix in any::<bool>(),
            upper_suffix in any::<bool>(),
        ) {
            let p_in_name = if upper_prefix {
                prefix.to_ascii_uppercase()
            } else {
                prefix.to_ascii_lowercase()
            };
            let s_in_name = if upper_suffix {
                suffix.to_ascii_uppercase()
            } else {
                suffix.to_ascii_lowercase()
            };
            let matching_name = format!("{p_in_name}{middle}{s_in_name}");

            let filter = Filter::FileNamePrefixSuffix {
                prefix: prefix.clone(),
                suffix: suffix.clone(),
            };

            prop_assert!(filter.matches(&matching_name));
            prop_assert_eq!(
                filter.matches(&matching_name),
                reference_matches(&matching_name, &prefix, &suffix)
            );
            prop_assert_eq!(
                filter.matches(&middle),
                reference_matches(&middle, &prefix, &suffix)
            );
        }
    }
}
