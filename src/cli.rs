use clap::{Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(
    name = "cleanup",
    version,
    about = "CLI dọn dẹp Windows an toàn",
    arg_required_else_help = true
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Quét và thống kê số file, dung lượng của các mục dọn dẹp (chỉ đọc)
    Scan {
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

        /// Chỉ chạy một mục theo id (temp, crash_dumps, thumbcache)
        #[arg(long, value_name = "ID")]
        only: Option<String>,

        /// In toàn bộ đường dẫn ở chế độ dry-run hoặc chi tiết file bị bỏ qua
        #[arg(short, long)]
        verbose: bool,
    },
}

#[cfg(test)]
mod tests {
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
}
