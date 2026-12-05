mod cli;
mod delete;
mod report;
mod scan;
mod targets;

use std::fs;
use std::io::Write;
use std::time::Duration;

use anyhow::{Result, bail};
use clap::Parser;

use cli::{Cli, Command};
use delete::DeleteMode;
use report::{CleanLogger, CleanPlanItem, TargetCleanOutcome};
use targets::Target;

/// Điều phối xóa thật trên danh sách target: ghi log theo từng file qua callback và flush sau mỗi target.
/// Nếu 1 target lỗi (ví dụ root thuộc danh sách cấm), ghi lỗi vào log và vẫn tiếp tục các target còn lại.
fn run_clean_real<'a, W: Write>(
    targets: &'a [Target],
    older_than: Option<u64>,
    mode: DeleteMode,
    logger: &mut CleanLogger<W>,
) -> Vec<(&'a Target, TargetCleanOutcome)> {
    let mut results = Vec::with_capacity(targets.len());

    for target in targets {
        let days = older_than.unwrap_or(target.default_older_than_days);
        let threshold = Duration::from_secs(days.saturating_mul(86_400));

        if fs::symlink_metadata(&target.root).is_err() {
            logger.log_target_not_found(target);
            logger.flush();
            results.push((target, TargetCleanOutcome::NotFound));
            continue;
        }

        logger.log_target_start(target);
        // Kiểm tra root cấm trước khi quét để tránh duyệt cả ổ đĩa (vd C:\) khi cấu hình sai.
        if let Err(err) = delete::execute(&[], &target.root, threshold, DeleteMode::DryRun) {
            let msg = format!("{err:#}");
            logger.log_target_error(target, &msg);
            logger.flush();
            results.push((target, TargetCleanOutcome::Error(msg)));
            continue;
        }

        let candidates = scan::collect_candidates(target, threshold);
        let outcome =
            match delete::execute_with_hook(&candidates, &target.root, threshold, mode, |ev| {
                logger.log_event(ev)
            }) {
                Ok(report) => {
                    logger.log_target_done(target, &report);
                    TargetCleanOutcome::Done(report)
                }
                Err(err) => {
                    let msg = format!("{err:#}");
                    logger.log_target_error(target, &msg);
                    TargetCleanOutcome::Error(msg)
                }
            };
        logger.flush();
        results.push((target, outcome));
    }

    results
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Command::Scan { verbose } => {
            let targets = targets::default_targets();
            let results: Vec<_> = targets
                .iter()
                .map(|target| (target, scan::scan_target(target)))
                .collect();
            report::print_report(&results, verbose)?;
        }
        Command::Clean {
            yes,
            permanent,
            older_than,
            only,
            verbose,
        } => {
            let targets = targets::filter_targets(targets::default_targets(), only.as_deref())?;
            let mode = match (yes, permanent) {
                (false, _) => DeleteMode::DryRun,
                (true, false) => DeleteMode::RecycleBin,
                (true, true) => DeleteMode::Permanent,
            };

            if mode == DeleteMode::DryRun {
                let mut plans = Vec::with_capacity(targets.len());
                for target in &targets {
                    let days = older_than.unwrap_or(target.default_older_than_days);
                    let threshold = Duration::from_secs(days.saturating_mul(86_400));
                    let exists = fs::symlink_metadata(&target.root).is_ok();
                    let candidates = if exists {
                        let _ = delete::execute(&[], &target.root, threshold, DeleteMode::DryRun)?;
                        scan::collect_candidates(target, threshold)
                    } else {
                        Vec::new()
                    };
                    plans.push(CleanPlanItem {
                        target,
                        exists,
                        older_than_days: days,
                        candidates,
                    });
                }
                report::print_dry_run_report(&plans, verbose)?;
            } else {
                // Mở file log TRƯỚC khi xóa để ghi tức thời từng file và không mất log khi có lỗi / Ctrl+C.
                let (mut logger, log_path) = CleanLogger::create_default(mode)?;
                let results = run_clean_real(&targets, older_than, mode, &mut logger);
                report::print_clean_summary(&results, mode, verbose)?;
                println!("Đã ghi log: {}", log_path.display());

                let error_count = results
                    .iter()
                    .filter(|(_, outcome)| matches!(outcome, TargetCleanOutcome::Error(_)))
                    .count();
                if error_count > 0 {
                    bail!("Hoàn tất với {error_count} mục bị lỗi");
                }
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use tempfile::TempDir;

    use super::run_clean_real;
    use crate::delete::DeleteMode;
    use crate::report::{CleanLogger, TargetCleanOutcome};
    use crate::targets::{Filter, Target};

    fn make_target(id: &str, root: PathBuf) -> Target {
        Target {
            id: id.to_string(),
            name: id.to_string(),
            root,
            filter: Filter::All,
            recursive: true,
            default_older_than_days: 0,
        }
    }

    #[test]
    fn target_error_does_not_abort_other_targets_and_logs_streaming() {
        let dir1 = TempDir::new().expect("tạo tempdir 1");
        let dir3 = TempDir::new().expect("tạo tempdir 3");
        let f1 = dir1.path().join("first.tmp");
        let f3 = dir3.path().join("third.tmp");
        fs::write(&f1, b"aaa").expect("ghi f1");
        fs::write(&f3, b"bbb").expect("ghi f3");

        // Target ở giữa trỏ vào gốc ổ đĩa C:\ → execute phải từ chối bằng Err (không đụng gì tới C:\).
        let targets = vec![
            make_target("t1", dir1.path().to_path_buf()),
            make_target("forbidden_mid", PathBuf::from(r"C:\")),
            make_target("t3", dir3.path().to_path_buf()),
        ];

        let mut logger =
            CleanLogger::from_writer(Vec::<u8>::new(), DeleteMode::Permanent, 1_700_000_000)
                .expect("khởi tạo logger");
        let results = run_clean_real(&targets, None, DeleteMode::Permanent, &mut logger);

        assert_eq!(results.len(), 3);
        assert!(matches!(results[0].1, TargetCleanOutcome::Done(ref r) if r.deleted_files == 1));
        assert!(matches!(results[1].1, TargetCleanOutcome::Error(_)));
        assert!(matches!(results[2].1, TargetCleanOutcome::Done(ref r) if r.deleted_files == 1));
        assert!(!f1.exists());
        assert!(!f3.exists());

        let log_bytes = logger.into_inner().expect("lấy buffer log");
        let log_text = String::from_utf8(log_bytes).expect("log UTF-8");
        assert!(log_text.contains("[TARGET:t1]"));
        assert!(log_text.contains("DELETED\t") && log_text.contains("first.tmp"));
        assert!(log_text.contains("[TARGET:forbidden_mid] error="));
        assert!(log_text.contains("[TARGET:t3]"));
        assert!(log_text.contains("third.tmp"));
    }
}
