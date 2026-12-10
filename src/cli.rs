use std::path::PathBuf;

use clap::{Parser, Subcommand};

use crate::large_files::{DEFAULT_MIN_SIZE_ARG, DEFAULT_TOP_PER_GROUP, parse_size_bytes};

#[derive(Parser, Debug)]
#[command(
    name = "cleanup",
    version,
    about = "CLI dọn dẹp Windows an toàn",
    arg_required_else_help = true
)]
pub struct Cli {
    /// File rules TOML tùy chỉnh cho scan, clean hàng loạt hoặc rules
    #[arg(long, global = true, value_name = "FILE")]
    pub rules: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Quét và thống kê số file, dung lượng của các mục dọn dẹp (chỉ đọc)
    Scan {
        /// Chỉ quét một rule theo id
        #[arg(long, value_name = "ID")]
        only: Option<String>,

        /// In chi tiết các đường dẫn không đọc được
        #[arg(short, long)]
        verbose: bool,
    },

    /// Dọn các mục tạm (dry-run mặc định, dùng --yes hoặc --interactive để dọn)
    Clean {
        /// Thực sự xóa file (mặc định chuyển vào Recycle Bin)
        #[arg(long)]
        yes: bool,

        /// Chọn từng file trong menu và xác nhận chuyển vào Thùng rác
        #[arg(long, conflicts_with_all = ["yes", "permanent", "older_than", "rules", "verbose"])]
        interactive: bool,

        /// Số dòng mỗi trang của menu (mặc định 20)
        #[arg(long, value_name = "N", requires = "interactive", value_parser = parse_positive_count)]
        page_size: Option<usize>,

        /// Xóa vĩnh viễn thay vì chuyển vào Recycle Bin (bắt buộc đi kèm --yes)
        #[arg(long, requires = "yes")]
        permanent: bool,

        /// Ghi đè ngưỡng tuổi tối thiểu của file (tính theo ngày)
        #[arg(long, value_name = "NGÀY")]
        older_than: Option<u64>,

        /// Chỉ chạy một rule theo id
        #[arg(long, value_name = "ID")]
        only: Option<String>,

        /// In toàn bộ đường dẫn ở chế độ dry-run hoặc chi tiết file bị bỏ qua
        #[arg(short, long)]
        verbose: bool,
    },

    /// Liệt kê, kiểm tra hoặc xuất bộ rules mặc định
    Rules {
        /// Chỉ kiểm tra (validate) một file rules TOML rồi in kết quả
        #[arg(long, value_name = "FILE", conflicts_with = "dump_default")]
        check: Option<PathBuf>,

        /// In nội dung rules mặc định (TOML thuần) ra stdout để chép ra chỉnh sửa
        #[arg(long, conflicts_with = "check")]
        dump_default: bool,
    },

    /// Kiểm kê file lớn trên ổ hệ thống theo nhóm phân loại (chỉ đọc, không xóa)
    LargeFiles {
        /// Thư mục tuyệt đối trên ổ hệ thống cần quét (mặc định: gốc %SystemDrive%, vd C:\)
        #[arg(long, value_name = "DIR")]
        path: Option<PathBuf>,

        /// Ngưỡng kích thước logic tối thiểu (vd: 512MiB, 1GiB, 500MB)
        #[arg(
            long,
            value_name = "SIZE",
            default_value = DEFAULT_MIN_SIZE_ARG,
            value_parser = parse_min_size_arg
        )]
        min_size: u64,

        /// Số file lớn nhất hiển thị cho mỗi nhóm
        #[arg(
            long,
            value_name = "N",
            default_value_t = DEFAULT_TOP_PER_GROUP,
            value_parser = parse_positive_count
        )]
        top: usize,

        /// In chi tiết các đường dẫn bị bỏ qua (không đủ quyền, reparse, OneDrive...)
        #[arg(short, long)]
        verbose: bool,
    },

    /// Xem dung lượng trên ổ theo từng thư mục (chỉ đọc)
    DiskUsage {
        /// Thư mục tuyệt đối trên ổ hệ thống (mặc định: gốc %SystemDrive%)
        #[arg(long, value_name = "DIR")]
        path: Option<PathBuf>,

        /// Số dòng lớn nhất hiển thị trong bảng
        #[arg(long, value_name = "N", default_value_t = 15, value_parser = parse_positive_count)]
        top: usize,
    },
}

fn parse_min_size_arg(raw: &str) -> Result<u64, String> {
    parse_size_bytes(raw).map_err(|e| e.to_string())
}

fn parse_positive_count(raw: &str) -> Result<usize, String> {
    let n: usize = raw
        .trim()
        .parse()
        .map_err(|_| format!("Giá trị '{raw}' không hợp lệ (cần số nguyên dương)"))?;
    if n == 0 {
        return Err("Giá trị phải lớn hơn 0".to_string());
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use clap::Parser;

    use super::{Cli, Command};

    #[test]
    fn cli_permanent_without_yes_is_error() {
        let err = Cli::try_parse_from(["cleanup", "clean", "--permanent"]);
        assert!(err.is_err(), "--permanent mà thiếu --yes phải báo lỗi");

        let ok = Cli::try_parse_from(["cleanup", "clean", "--yes", "--permanent"])
            .expect("--yes --permanent phải hợp lệ");
        match ok.command {
            Command::Clean { yes, permanent, .. } => {
                assert!(yes);
                assert!(permanent);
            }
            _ => panic!("mong đợi subcommand Clean"),
        }
    }

    #[test]
    fn cli_rules_subcommand_and_global_rules_flag() {
        let parsed = Cli::try_parse_from(["cleanup", "rules"]).expect("cleanup rules hợp lệ");
        assert!(parsed.rules.is_none());
        assert!(matches!(
            parsed.command,
            Command::Rules {
                check: None,
                dump_default: false
            }
        ));

        let check = Cli::try_parse_from(["cleanup", "rules", "--check", "custom.toml"])
            .expect("rules --check hợp lệ");
        assert!(matches!(
            check.command,
            Command::Rules {
                check: Some(ref p),
                dump_default: false
            } if p == &PathBuf::from("custom.toml")
        ));

        let dump = Cli::try_parse_from(["cleanup", "rules", "--dump-default"])
            .expect("rules --dump-default hợp lệ");
        assert!(matches!(
            dump.command,
            Command::Rules {
                check: None,
                dump_default: true
            }
        ));

        assert!(
            Cli::try_parse_from(["cleanup", "rules", "--check", "a.toml", "--dump-default"])
                .is_err(),
            "--check và --dump-default phải loại trừ nhau"
        );

        let scan = Cli::try_parse_from([
            "cleanup",
            "scan",
            "--rules",
            "my.toml",
            "--only",
            "edge_cache",
        ])
        .expect("scan --rules --only hợp lệ");
        assert_eq!(scan.rules, Some(PathBuf::from("my.toml")));
        assert!(matches!(
            scan.command,
            Command::Scan {
                only: Some(ref id),
                verbose: false
            } if id == "edge_cache"
        ));

        let clean =
            Cli::try_parse_from(["cleanup", "--rules", "my.toml", "clean", "--only", "temp"])
                .expect("--rules trước subcommand clean hợp lệ");
        assert_eq!(clean.rules, Some(PathBuf::from("my.toml")));
        assert!(matches!(
            clean.command,
            Command::Clean {
                only: Some(ref id),
                ..
            } if id == "temp"
        ));
    }

    #[test]
    fn cli_large_files_defaults_options_and_rejects_delete_flags() {
        let def = Cli::try_parse_from(["cleanup", "large-files"])
            .expect("cleanup large-files mặc định hợp lệ");
        assert!(matches!(
            def.command,
            Command::LargeFiles {
                path: None,
                min_size: 536_870_912,
                top: 10,
                verbose: false
            }
        ));

        let custom = Cli::try_parse_from([
            "cleanup",
            "large-files",
            "--path",
            r"C:\Users",
            "--min-size",
            "1GiB",
            "--top",
            "25",
            "--verbose",
        ])
        .expect("large-files với tùy chọn đầy đủ hợp lệ");
        assert!(matches!(
            custom.command,
            Command::LargeFiles {
                path: Some(ref p),
                min_size: 1_073_741_824,
                top: 25,
                verbose: true
            } if p == &PathBuf::from(r"C:\Users")
        ));

        assert!(
            Cli::try_parse_from(["cleanup", "large-files", "--yes"]).is_err(),
            "large-files tuyệt đối không có cờ --yes"
        );
        assert!(
            Cli::try_parse_from(["cleanup", "large-files", "--permanent"]).is_err(),
            "large-files tuyệt đối không có cờ --permanent"
        );
        assert!(
            Cli::try_parse_from(["cleanup", "large-files", "--min-size", "0"]).is_err(),
            "--min-size 0 phải bị từ chối"
        );
        assert!(
            Cli::try_parse_from(["cleanup", "large-files", "--top", "0"]).is_err(),
            "--top 0 phải bị từ chối"
        );
    }
}
