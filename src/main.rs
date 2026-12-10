mod cli;
mod config;
mod delete;
mod disk_usage;
mod interactive;
mod large_files;
mod process;
mod report;
mod scan;
mod targets;

use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::time::Duration;

use anyhow::{Result, bail};
use clap::Parser;

use cli::{Cli, Command};
use config::{AncestorCheck, ResolvedRule, Rule, RuleStatus, SkippedRoot};
use delete::DeleteMode;
use large_files::LargeFilesOptions;
use process::ProcessQueryError;
use report::{
    CleanLogger, CleanPlanItem, ScanEntryStatus, ScanReportEntry, SkippedRuleNotice,
    TargetCleanOutcome,
};
use scan::ScanStatus;
use targets::Target;

/// Một target đã phân giải kèm điều kiện `skip_if_running` để tái kiểm tra ngay trước khi xóa.
struct CleanTarget {
    target: Target,
    skip_if_running: Vec<String>,
}

/// Tập mục tiêu và thông báo bỏ qua chuẩn bị cho lệnh `clean` (cả dry-run và `--yes`).
struct CleanWorkload {
    targets: Vec<CleanTarget>,
    empty_wildcard_rules: Vec<(String, String)>,
    skipped_rules: Vec<SkippedRuleNotice>,
    skipped_roots: Vec<(String, SkippedRoot)>,
}

/// Chỉ truy vấn `tasklist` khi danh sách rule có ít nhất 1 rule khai báo `skip_if_running`.
fn query_processes_if_needed(
    rules: &[Rule],
) -> Option<std::result::Result<HashSet<String>, ProcessQueryError>> {
    if rules.iter().any(Rule::has_process_condition) {
        Some(process::running_processes())
    } else {
        None
    }
}

/// Chuyển các rule đã phân giải thành danh sách dòng báo cáo cho `scan`.
/// Với rule có process đang chạy hoặc lỗi `tasklist`, `scan` vẫn thống kê dung lượng kèm ghi chú.
fn run_scan_entries(resolved_rules: &[ResolvedRule]) -> Vec<ScanReportEntry> {
    let mut entries = Vec::with_capacity(resolved_rules.len());

    for item in resolved_rules {
        if let RuleStatus::Skipped(reason) = &item.status {
            entries.push(ScanReportEntry {
                id: item.rule.id.clone(),
                name: item.rule.name.clone(),
                path_display: "-".to_string(),
                files: 0,
                bytes: 0,
                status: ScanEntryStatus::Skipped(reason.clone()),
                note: None,
                errors: Vec::new(),
                skipped_roots: item.skipped_roots.clone(),
            });
            continue;
        }

        let note = match &item.status {
            RuleStatus::ProcessRunning(procs) => Some(format!(
                "đang chạy ({}) — clean sẽ bỏ qua",
                procs.join(", ")
            )),
            RuleStatus::ProcessCheckFailed(err) => Some(format!(
                "không kiểm tra được tiến trình — clean sẽ bỏ qua ({err})"
            )),
            RuleStatus::Ok | RuleStatus::Skipped(_) => None,
        };

        if item.roots.is_empty() {
            entries.push(ScanReportEntry {
                id: item.rule.id.clone(),
                name: item.rule.name.clone(),
                path_display: if item.has_wildcard {
                    "(không tìm thấy thư mục khớp)".to_string()
                } else {
                    item.rule.paths().join(", ")
                },
                files: 0,
                bytes: 0,
                status: ScanEntryStatus::NotFound,
                note,
                errors: Vec::new(),
                skipped_roots: item.skipped_roots.clone(),
            });
            continue;
        }

        let mut total_files: u64 = 0;
        let mut total_bytes: u64 = 0;
        let mut any_found = false;
        let mut errors = Vec::new();

        for root in &item.roots {
            let target = item.rule.to_target(root.clone());
            let res = scan::scan_target(&target);
            if res.status == ScanStatus::Ok {
                any_found = true;
                total_files += res.files;
                total_bytes = total_bytes.saturating_add(res.bytes);
            }
            errors.extend(res.errors);
        }

        let path_display = if item.roots.len() == 1 {
            item.roots[0].display().to_string()
        } else {
            format!("{} thư mục (đã mở rộng)", item.roots.len())
        };

        entries.push(ScanReportEntry {
            id: item.rule.id.clone(),
            name: item.rule.name.clone(),
            path_display,
            files: total_files,
            bytes: total_bytes,
            status: if any_found {
                ScanEntryStatus::Ok
            } else {
                ScanEntryStatus::NotFound
            },
            note,
            errors,
            skipped_roots: item.skipped_roots.clone(),
        });
    }

    entries
}

/// Tách danh sách `ResolvedRule` thành các `CleanTarget` hợp lệ để dọn và danh sách rule/root bị bỏ qua.
/// Fail-closed: mọi rule có `ProcessRunning` hoặc `ProcessCheckFailed` đều bị bỏ qua hoàn toàn.
fn prepare_clean_workload(resolved_rules: &[ResolvedRule]) -> CleanWorkload {
    let mut targets = Vec::new();
    let mut empty_wildcard_rules = Vec::new();
    let mut skipped_rules = Vec::new();
    let mut skipped_roots = Vec::new();

    for item in resolved_rules {
        for sr in &item.skipped_roots {
            skipped_roots.push((item.rule.id.clone(), sr.clone()));
        }

        match &item.status {
            RuleStatus::Skipped(reason) => {
                skipped_rules.push(SkippedRuleNotice {
                    id: item.rule.id.clone(),
                    name: item.rule.name.clone(),
                    reason: reason.clone(),
                });
            }
            RuleStatus::ProcessRunning(procs) => {
                skipped_rules.push(SkippedRuleNotice {
                    id: item.rule.id.clone(),
                    name: item.rule.name.clone(),
                    reason: format!("đang chạy ({})", procs.join(", ")),
                });
            }
            RuleStatus::ProcessCheckFailed(err) => {
                skipped_rules.push(SkippedRuleNotice {
                    id: item.rule.id.clone(),
                    name: item.rule.name.clone(),
                    reason: format!("không kiểm tra được tiến trình đang chạy: {err}"),
                });
            }
            RuleStatus::Ok => {
                if item.roots.is_empty() {
                    if item.has_wildcard {
                        empty_wildcard_rules.push((item.rule.id.clone(), item.rule.name.clone()));
                    }
                    continue;
                }
                for root in &item.roots {
                    targets.push(CleanTarget {
                        target: item.rule.to_target(root.clone()),
                        skip_if_running: item.rule.skip_if_running.clone(),
                    });
                }
            }
        }
    }

    CleanWorkload {
        targets,
        empty_wildcard_rules,
        skipped_rules,
        skipped_roots,
    }
}

/// Xây dựng danh sách kế hoạch dry-run cho từng target.
fn build_dry_run_plans<'a>(
    targets: &'a [CleanTarget],
    older_than: Option<u64>,
) -> Result<Vec<CleanPlanItem<'a>>> {
    let mut plans = Vec::with_capacity(targets.len());
    for item in targets {
        let target = &item.target;
        let days = older_than.unwrap_or(target.min_age_days);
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
    Ok(plans)
}

/// Kiểm tra CE12 trên toàn bộ thành phần của root thật sát trước khi quét/xóa.
/// Trả về `Some(outcome)` nếu cần dừng target này (không tồn tại, dính reparse point, hoặc lỗi metadata).
fn check_root_safety_before_access<W: Write>(
    target: &Target,
    logger: &mut CleanLogger<W>,
) -> Option<TargetCleanOutcome> {
    match config::check_ancestors_no_reparse(&target.root) {
        AncestorCheck::ExistsDir | AncestorCheck::ExistsNotDir => None,
        AncestorCheck::NotFound => {
            logger.log_target_not_found(target);
            logger.flush();
            Some(TargetCleanOutcome::NotFound)
        }
        AncestorCheck::ReparsePoint { component } => {
            let reason = format!(
                "đường dẫn chứa symlink/junction tại: {} (CE12)",
                component.display()
            );
            logger.log_target_skipped(target, &reason);
            logger.flush();
            Some(TargetCleanOutcome::Skipped(reason))
        }
        AncestorCheck::MetadataError { component, error } => {
            let reason = format!(
                "không đọc được metadata tại {}: {error}",
                component.display()
            );
            logger.log_target_error(target, &reason);
            logger.flush();
            Some(TargetCleanOutcome::Error(reason))
        }
    }
}

/// Điều phối xóa thật trên danh sách target:
/// - Tái kiểm tra CE12 (reparse từng thành phần) sát trước khi quét và sát trước khi xóa.
/// - Với target có `skip_if_running`, kiểm tra lại tiến trình đang chạy ngay trước `delete::execute_with_hook`
///   (fail-closed khi truy vấn lỗi). Target không có điều kiện không truy vấn thêm.
/// - Nếu 1 target lỗi/bỏ qua thì ghi log và vẫn tiếp tục các target còn lại.
fn run_clean_real_with<'a, W, F>(
    targets: &'a [CleanTarget],
    older_than: Option<u64>,
    mode: DeleteMode,
    logger: &mut CleanLogger<W>,
    mut query_processes: F,
) -> Vec<(&'a Target, TargetCleanOutcome)>
where
    W: Write,
    F: FnMut() -> std::result::Result<HashSet<String>, ProcessQueryError>,
{
    let mut results = Vec::with_capacity(targets.len());

    for item in targets {
        let target = &item.target;
        let days = older_than.unwrap_or(target.min_age_days);
        let threshold = Duration::from_secs(days.saturating_mul(86_400));

        // 1. Tái kiểm tra CE12 sát trước khi quét root thật.
        if let Some(early_outcome) = check_root_safety_before_access(target, logger) {
            results.push((target, early_outcome));
            continue;
        }

        logger.log_target_start(target);
        // 2. Kiểm tra root cấm trước khi quét để tránh duyệt cả ổ đĩa (vd C:\) khi cấu hình sai.
        if let Err(err) = delete::execute(&[], &target.root, threshold, DeleteMode::DryRun) {
            let msg = format!("{err:#}");
            logger.log_target_error(target, &msg);
            logger.flush();
            results.push((target, TargetCleanOutcome::Error(msg)));
            continue;
        }

        let candidates = scan::collect_candidates(target, threshold);

        // 3. Kiểm tra lại `skip_if_running` ngay trước khi gọi `delete::execute_with_hook`
        //    (tránh trường hợp người dùng mở trình duyệt trong lúc các target khác đang dọn).
        if !item.skip_if_running.is_empty() {
            match query_processes() {
                Ok(running) => {
                    let matched = process::find_running_matches(&item.skip_if_running, &running);
                    if !matched.is_empty() {
                        let reason = format!(
                            "đang chạy ({}) — phát hiện trước khi xóa",
                            matched.join(", ")
                        );
                        logger.log_target_skipped(target, &reason);
                        logger.flush();
                        results.push((target, TargetCleanOutcome::Skipped(reason)));
                        continue;
                    }
                }
                Err(err) => {
                    let reason =
                        format!("không kiểm tra được tiến trình đang chạy trước khi xóa: {err}");
                    logger.log_target_skipped(target, &reason);
                    logger.flush();
                    results.push((target, TargetCleanOutcome::Skipped(reason)));
                    continue;
                }
            }
        }

        // 4. Tái kiểm tra CE12 sát trước khi xóa thật.
        if let Some(late_outcome) = check_root_safety_before_access(target, logger) {
            results.push((target, late_outcome));
            continue;
        }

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
        Command::Rules {
            check,
            dump_default,
        } => {
            if dump_default {
                // Giữ --dump-default là TOML thuần trên stdout để người dùng chuyển hướng thẳng ra file.
                print!("{}", config::DEFAULT_RULES_TOML);
                return Ok(());
            }

            if let Some(check_path) = check {
                let cfg = config::load_and_validate_file(&check_path)?;
                println!("Đang dùng rules: {}", check_path.display());
                println!("Hợp lệ: {} rule đã vượt qua kiểm tra.", cfg.rule.len());

                // Chạy phân giải đường dẫn để hiển thị rõ các root bị bỏ qua theo CE12 (nếu có).
                let resolved = config::resolve_rules(&cfg.rule, None);
                let skipped_roots: Vec<(&str, &SkippedRoot)> = resolved
                    .iter()
                    .flat_map(|item| {
                        item.skipped_roots
                            .iter()
                            .map(move |sr| (item.rule.id.as_str(), sr))
                    })
                    .collect();
                if !skipped_roots.is_empty() {
                    println!("\nRoot sẽ bị bỏ qua ({}):", skipped_roots.len());
                    for (rule_id, sr) in skipped_roots {
                        println!("  [{rule_id}] {}: {}", sr.path.display(), sr.reason);
                    }
                }
                return Ok(());
            }

            let (cfg, source) = config::load_rules(cli.rules.as_deref())?;
            println!("Đang dùng rules: {source}");
            let proc_state = query_processes_if_needed(&cfg.rule);
            let resolved =
                config::resolve_rules(&cfg.rule, proc_state.as_ref().map(|r| r.as_ref()));
            report::print_rules_list(&resolved)?;
        }
        Command::Scan { only, verbose } => {
            let (cfg, source) = config::load_rules(cli.rules.as_deref())?;
            println!("Đang dùng rules: {source}");
            let selected = config::filter_rules_by_id(cfg.rule, only.as_deref())?;
            let proc_state = query_processes_if_needed(&selected);
            let resolved =
                config::resolve_rules(&selected, proc_state.as_ref().map(|r| r.as_ref()));
            let entries = run_scan_entries(&resolved);
            report::print_scan_report(&entries, verbose)?;
        }
        Command::Clean {
            yes,
            interactive,
            page_size,
            permanent,
            older_than,
            only,
            verbose,
        } => {
            if interactive {
                return interactive::run(only.as_deref(), page_size.unwrap_or(20));
            }
            let (cfg, source) = config::load_rules(cli.rules.as_deref())?;
            println!("Đang dùng rules: {source}");
            let selected = config::filter_rules_by_id(cfg.rule, only.as_deref())?;
            let proc_state = query_processes_if_needed(&selected);
            let resolved =
                config::resolve_rules(&selected, proc_state.as_ref().map(|r| r.as_ref()));
            let workload = prepare_clean_workload(&resolved);

            let mode = match (yes, permanent) {
                (false, _) => DeleteMode::DryRun,
                (true, false) => DeleteMode::RecycleBin,
                (true, true) => DeleteMode::Permanent,
            };

            if mode == DeleteMode::DryRun {
                let plans = build_dry_run_plans(&workload.targets, older_than)?;
                report::print_dry_run_report(
                    &plans,
                    &workload.empty_wildcard_rules,
                    &workload.skipped_rules,
                    &workload.skipped_roots,
                    verbose,
                )?;
            } else {
                // Mở file log TRƯỚC khi xóa để ghi tức thời từng file và không mất log khi có lỗi / Ctrl+C.
                let (mut logger, log_path) = CleanLogger::create_default(mode)?;
                for skipped in &workload.skipped_rules {
                    logger.log_rule_skipped(&skipped.id, &skipped.reason);
                }
                for (rule_id, sr) in &workload.skipped_roots {
                    logger.log_root_skipped(rule_id, sr);
                }
                logger.flush();

                let results = run_clean_real_with(
                    &workload.targets,
                    older_than,
                    mode,
                    &mut logger,
                    process::running_processes,
                );
                report::print_clean_summary(
                    &results,
                    &workload.empty_wildcard_rules,
                    &workload.skipped_rules,
                    &workload.skipped_roots,
                    mode,
                    verbose,
                )?;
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
        Command::LargeFiles {
            path,
            min_size,
            top,
            verbose,
        } => {
            if cli.rules.is_some() {
                bail!(
                    "Lệnh `large-files` chỉ kiểm kê file lớn độc lập và không sử dụng tham số `--rules`"
                );
            }
            let report = large_files::scan_large_files(&LargeFilesOptions {
                path,
                min_size_bytes: min_size,
                top_per_group: top,
                collect_skipped_details: verbose,
            })?;
            report::print_large_files_report(&report, verbose)?;
        }
        Command::DiskUsage { path, top } => {
            if cli.rules.is_some() {
                bail!("Lệnh `disk-usage` không sử dụng tham số `--rules`");
            }
            disk_usage::run(path.as_deref(), top)?;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::fs;
    #[cfg(windows)]
    use std::path::Path;
    use std::path::PathBuf;
    #[cfg(windows)]
    use std::process::Command;

    use tempfile::TempDir;

    use super::{
        CleanTarget, build_dry_run_plans, prepare_clean_workload, run_clean_real_with,
        run_scan_entries,
    };
    use crate::config::{Rule, RulePath, resolve_rules_with};
    use crate::delete::DeleteMode;
    use crate::process::ProcessQueryError;
    use crate::report::{CleanLogger, ScanEntryStatus, TargetCleanOutcome, write_clean_summary};
    use crate::targets::{Filter, Target};

    fn make_clean_target(id: &str, root: PathBuf, skip_if_running: Vec<&str>) -> CleanTarget {
        CleanTarget {
            target: Target {
                id: id.to_string(),
                name: id.to_string(),
                root,
                filter: Filter::All,
                recursive: true,
                min_age_days: 0,
            },
            skip_if_running: skip_if_running.into_iter().map(str::to_string).collect(),
        }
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
    fn target_error_does_not_abort_other_targets_and_logs_streaming() {
        let dir1 = TempDir::new().expect("tạo tempdir 1");
        let dir3 = TempDir::new().expect("tạo tempdir 3");
        let f1 = dir1.path().join("first.tmp");
        let f3 = dir3.path().join("third.tmp");
        fs::write(&f1, b"aaa").expect("ghi f1");
        fs::write(&f3, b"bbb").expect("ghi f3");

        // Target ở giữa trỏ vào gốc ổ đĩa C:\ → execute phải từ chối bằng Err (không đụng gì tới C:\).
        let targets = vec![
            make_clean_target("t1", dir1.path().to_path_buf(), vec![]),
            make_clean_target("forbidden_mid", PathBuf::from(r"C:\"), vec![]),
            make_clean_target("t3", dir3.path().to_path_buf(), vec![]),
        ];

        let mut logger =
            CleanLogger::from_writer(Vec::<u8>::new(), DeleteMode::Permanent, 1_700_000_000)
                .expect("khởi tạo logger");
        let results =
            run_clean_real_with(&targets, None, DeleteMode::Permanent, &mut logger, || {
                panic!("không có target nào đặt skip_if_running nên không được gọi query_processes")
            });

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

    #[test]
    fn tasklist_error_fails_closed_for_clean_but_allows_unconditional_rules_and_scan() {
        let browser_dir = TempDir::new().expect("tạo tempdir browser");
        let plain_dir = TempDir::new().expect("tạo tempdir plain");

        let browser_file = browser_dir.path().join("cache_001.bin");
        let plain_file = plain_dir.path().join("temp_001.tmp");
        fs::write(&browser_file, b"browser_cache_data").expect("ghi file browser");
        fs::write(&plain_file, b"plain_temp_data").expect("ghi file plain");

        let rules = vec![
            Rule {
                id: "browser_rule".to_string(),
                name: "Browser Cache".to_string(),
                path: RulePath::Single(browser_dir.path().to_string_lossy().into_owned()),
                recursive: true,
                min_age_days: 0,
                file_prefix: None,
                file_suffix: None,
                skip_if_running: vec!["msedge.exe".to_string()],
                requires_admin: false,
            },
            Rule {
                id: "plain_rule".to_string(),
                name: "Plain Temp".to_string(),
                path: RulePath::Single(plain_dir.path().to_string_lossy().into_owned()),
                recursive: true,
                min_age_days: 0,
                file_prefix: None,
                file_suffix: None,
                skip_if_running: Vec::new(),
                requires_admin: false,
            },
        ];

        let proc_err = ProcessQueryError::SpawnFailed("tasklist.exe missing".to_string());
        let resolved = resolve_rules_with(&rules, |_| None, Some(Err(&proc_err)));

        // 1. Scan vẫn thống kê cả 2 rule, rule có skip_if_running kèm ghi chú cảnh báo.
        let scan_entries = run_scan_entries(&resolved);
        assert_eq!(scan_entries.len(), 2);
        assert_eq!(scan_entries[0].status, ScanEntryStatus::Ok);
        assert_eq!(scan_entries[0].files, 1);
        assert!(
            scan_entries[0]
                .note
                .as_deref()
                .is_some_and(|n| n.contains("không kiểm tra được tiến trình")),
            "scan phải gắn ghi chú lỗi tasklist: {:?}",
            scan_entries[0].note
        );
        assert_eq!(scan_entries[1].status, ScanEntryStatus::Ok);
        assert_eq!(scan_entries[1].files, 1);
        assert!(scan_entries[1].note.is_none());

        // 2. Clean (dry-run và xóa thật): bỏ qua browser_rule (fail-closed), vẫn chạy plain_rule.
        let workload = prepare_clean_workload(&resolved);
        assert_eq!(workload.targets.len(), 1);
        assert_eq!(workload.targets[0].target.id, "plain_rule");
        assert_eq!(workload.skipped_rules.len(), 1);
        assert_eq!(workload.skipped_rules[0].id, "browser_rule");
        assert!(
            workload.skipped_rules[0]
                .reason
                .contains("không kiểm tra được tiến trình")
        );

        let dry_plans = build_dry_run_plans(&workload.targets, None).expect("dry-run hợp lệ");
        assert_eq!(dry_plans.len(), 1);
        assert_eq!(dry_plans[0].candidates.len(), 1);

        let mut logger =
            CleanLogger::from_writer(Vec::<u8>::new(), DeleteMode::Permanent, 1_700_000_000)
                .expect("tạo logger");
        let results = run_clean_real_with(
            &workload.targets,
            None,
            DeleteMode::Permanent,
            &mut logger,
            || panic!("plain_rule không có skip_if_running nên không gọi query_processes"),
        );
        assert_eq!(results.len(), 1);
        assert!(browser_file.exists(), "file browser phải được giữ nguyên");
        assert!(!plain_file.exists(), "file không có điều kiện vẫn được dọn");
    }

    #[test]
    fn clean_real_rechecks_skip_if_running_mid_run_and_skips_when_started() {
        let dir1 = TempDir::new().expect("tạo tempdir 1");
        let dir_edge = TempDir::new().expect("tạo tempdir edge");
        let dir3 = TempDir::new().expect("tạo tempdir 3");

        let f1 = dir1.path().join("a.tmp");
        let f_edge = dir_edge.path().join("edge_cache.dat");
        let f3 = dir3.path().join("c.tmp");
        fs::write(&f1, b"111").expect("ghi f1");
        fs::write(&f_edge, b"edge").expect("ghi f_edge");
        fs::write(&f3, b"333").expect("ghi f3");

        let targets = vec![
            make_clean_target("temp", dir1.path().to_path_buf(), vec![]),
            make_clean_target(
                "edge_cache",
                dir_edge.path().to_path_buf(),
                vec!["msedge.exe"],
            ),
            make_clean_target("other", dir3.path().to_path_buf(), vec![]),
        ];

        let mut logger =
            CleanLogger::from_writer(Vec::<u8>::new(), DeleteMode::Permanent, 1_700_000_000)
                .expect("tạo logger");
        let mut query_calls = 0usize;
        let results =
            run_clean_real_with(&targets, None, DeleteMode::Permanent, &mut logger, || {
                query_calls += 1;
                // Mô phỏng người dùng vừa mở Edge trong lúc `temp` đang được dọn
                Ok(HashSet::from(["MSEDGE.EXE".to_string()]))
            });

        assert_eq!(
            query_calls, 1,
            "chỉ truy vấn tiến trình cho target có skip_if_running"
        );
        assert!(matches!(results[0].1, TargetCleanOutcome::Done(ref r) if r.deleted_files == 1));
        assert!(matches!(
            results[1].1,
            TargetCleanOutcome::Skipped(ref reason) if reason.contains("msedge.exe")
        ));
        assert!(matches!(results[2].1, TargetCleanOutcome::Done(ref r) if r.deleted_files == 1));

        assert!(!f1.exists());
        assert!(
            f_edge.exists(),
            "cache Edge phải được giữ nguyên khi Edge mở giữa chừng"
        );
        assert!(!f3.exists());

        let mut summary_buf = Vec::new();
        write_clean_summary(
            &mut summary_buf,
            &results,
            &[],
            &[],
            &[],
            DeleteMode::Permanent,
            false,
        )
        .expect("ghi summary");
        let summary_text = String::from_utf8(summary_buf).expect("summary UTF-8");
        assert!(summary_text.contains("[BỎ QUA]: đang chạy (msedge.exe)"));

        let log_text = String::from_utf8(logger.into_inner().expect("inner")).expect("log UTF-8");
        assert!(
            log_text.contains("[TARGET:edge_cache]")
                && log_text.contains("skipped=đang chạy (msedge.exe)")
        );
    }

    #[test]
    fn clean_real_rechecks_skip_if_running_fails_closed_on_mid_run_query_error() {
        let dir_edge = TempDir::new().expect("tạo tempdir edge");
        let dir_plain = TempDir::new().expect("tạo tempdir plain");
        let f_edge = dir_edge.path().join("edge.dat");
        let f_plain = dir_plain.path().join("plain.tmp");
        fs::write(&f_edge, b"edge").expect("ghi f_edge");
        fs::write(&f_plain, b"plain").expect("ghi f_plain");

        let targets = vec![
            make_clean_target(
                "edge_cache",
                dir_edge.path().to_path_buf(),
                vec!["msedge.exe"],
            ),
            make_clean_target("plain", dir_plain.path().to_path_buf(), vec![]),
        ];

        let mut logger =
            CleanLogger::from_writer(Vec::<u8>::new(), DeleteMode::Permanent, 1_700_000_000)
                .expect("tạo logger");
        let results =
            run_clean_real_with(&targets, None, DeleteMode::Permanent, &mut logger, || {
                Err(ProcessQueryError::NonZeroExit {
                    code: Some(5),
                    stderr: "access denied".to_string(),
                })
            });

        assert!(matches!(
            results[0].1,
            TargetCleanOutcome::Skipped(ref reason) if reason.contains("không kiểm tra được tiến trình")
        ));
        assert!(matches!(results[1].1, TargetCleanOutcome::Done(ref r) if r.deleted_files == 1));
        assert!(f_edge.exists(), "phải fail-closed và giữ nguyên file Edge");
        assert!(
            !f_plain.exists(),
            "target không có điều kiện vẫn phải chạy tiếp"
        );

        let log_text = String::from_utf8(logger.into_inner().expect("inner")).expect("log UTF-8");
        assert!(
            log_text.contains("[TARGET:edge_cache]")
                && log_text.contains("skipped=không kiểm tra được tiến trình")
        );
    }

    #[cfg(windows)]
    #[test]
    fn clean_real_rechecks_ce12_before_scanning_and_deleting_root() {
        let base = TempDir::new().expect("tạo tempdir chính");
        let outside = TempDir::new().expect("tạo tempdir ngoài");
        let after_dir = TempDir::new().expect("tạo tempdir sau");

        let outside_cache = outside.path().join("Cache");
        fs::create_dir_all(&outside_cache).expect("tạo thư mục ngoài");
        let secret_file = outside_cache.join("do_not_delete.bin");
        fs::write(&secret_file, b"keep_me").expect("ghi file ngoài");

        let after_file = after_dir.path().join("ok.tmp");
        fs::write(&after_file, b"delete_me").expect("ghi file sau");

        // Tổ tiên của root bị thay thành junction trỏ sang `outside` sau khi đã phân giải
        let anc_junction = base.path().join("app_data");
        create_junction(&anc_junction, outside.path());
        let tainted_root = anc_junction.join("Cache");

        let targets = vec![
            make_clean_target("tainted", tainted_root, vec![]),
            make_clean_target("after_ok", after_dir.path().to_path_buf(), vec![]),
        ];

        let mut logger =
            CleanLogger::from_writer(Vec::<u8>::new(), DeleteMode::Permanent, 1_700_000_000)
                .expect("tạo logger");
        let results =
            run_clean_real_with(&targets, None, DeleteMode::Permanent, &mut logger, || {
                panic!("không có skip_if_running nên không gọi query_processes")
            });

        assert!(matches!(
            results[0].1,
            TargetCleanOutcome::Skipped(ref reason) if reason.contains("CE12")
        ));
        assert!(matches!(results[1].1, TargetCleanOutcome::Done(ref r) if r.deleted_files == 1));
        assert!(
            secret_file.exists(),
            "file ngoài junction tuyệt đối không được bị xóa (CE12)"
        );
        assert!(
            !after_file.exists(),
            "target hợp lệ phía sau vẫn phải chạy tiếp"
        );

        let log_text = String::from_utf8(logger.into_inner().expect("inner")).expect("log UTF-8");
        assert!(log_text.contains("[TARGET:tainted]") && log_text.contains("CE12"));
    }
}
