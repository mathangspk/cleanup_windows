use clap::{Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(
    name = "cleanup",
    version,
    about = "CLI dọn dẹp Windows an toàn (chế độ chỉ đọc ở v0.1)",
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
}
