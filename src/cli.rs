use std::path::PathBuf;

use clap::{Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(
    name = "cleanup",
    version,
    about = "CLI dọn dẹp Windows an toàn",
    arg_required_else_help = true
)]
pub struct Cli {
    /// Đường dẫn file rules TOML tùy chỉnh (dùng được cho mọi lệnh)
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

    /// Dọn các mục tạm (mặc định là dry-run, cần --yes để xóa thật)
    Clean {
        /// Thực sự xóa file (mặc định chuyển vào Recycle Bin)
        #[arg(long)]
        yes: bool,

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
}
