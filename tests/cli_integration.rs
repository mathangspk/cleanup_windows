use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

use tempfile::TempDir;

const BIN_PATH: &str = env!("CARGO_BIN_EXE_cleanup");

#[cfg(windows)]
#[test]
fn cli_disk_usage_counts_hard_links_once_and_keeps_junction_targets_out() {
    let temp = TempDir::new().unwrap();
    let root = temp.path().join("volume-fixture");
    let big = root.join("thư mục lớn");
    let small = root.join("small");
    let outside = temp.path().join("outside");
    for directory in [&big, &small, &outside] {
        fs::create_dir_all(directory).unwrap();
    }
    let input = big.join("data.bin");
    let alias = small.join("hard-link.bin");
    let untouched = outside.join("do-not-count.bin");
    fs::write(&input, vec![7; 1024 * 1024]).unwrap();
    fs::hard_link(&input, &alias).unwrap();
    fs::write(small.join("small.bin"), vec![4; 8192]).unwrap();
    fs::write(&untouched, vec![1; 1024 * 1024]).unwrap();
    let junction = root.join("skip-junction");
    create_junction(&junction, &outside);

    let result = Command::new(BIN_PATH)
        .args(["disk-usage", "--path"])
        .arg(&root)
        .args(["--top", "3"])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let stdout = String::from_utf8(result.stdout).unwrap();
    assert!(stdout.contains("trong 2 file"), "{stdout}");
    assert!(stdout.contains("thư mục lớn"), "{stdout}");
    assert!(stdout.contains("small"), "{stdout}");
    assert!(stdout.contains("skip-junction  (1 mục bỏ qua)"), "{stdout}");
    assert_eq!(fs::metadata(&untouched).unwrap().len(), 1024 * 1024);
    assert_eq!(fs::metadata(&alias).unwrap().len(), 1024 * 1024);

    let rejected = Command::new(BIN_PATH)
        .args(["disk-usage", "--path"])
        .arg(&junction)
        .output()
        .unwrap();
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("Không đọc được dung lượng"));
}

#[test]
fn cli_disk_usage_rejects_clean_options_and_paths_outside_the_system_drive() {
    for options in [
        &["--path", r"\\server\share"][..],
        &["--path", r"C:\Users\..\Windows"],
        &["--path", "."],
        &["--rules", "custom.toml"],
        &["--yes"],
        &["--top", "0"],
    ] {
        let result = Command::new(BIN_PATH)
            .arg("disk-usage")
            .args(options)
            .output()
            .unwrap();
        assert!(!result.status.success(), "{options:?}");
    }
}

#[test]
fn cli_interactive_rejects_redirected_input_and_conflicting_options() {
    let fixture = TempDir::new().unwrap();
    let file = fixture.path().join("keep.dat");
    fs::write(&file, b"keep").unwrap();
    let captured = Command::new(BIN_PATH)
        .args(["clean", "--interactive", "--only", "temp"])
        .env("TEMP", fixture.path())
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!captured.status.success());
    assert!(String::from_utf8_lossy(&captured.stderr).contains("desktop"));
    for options in [
        &["--yes"][..],
        &["--permanent"],
        &["--older-than", "0"],
        &["--rules", "custom.toml"],
        &["--verbose"],
    ] {
        let rejected = Command::new(BIN_PATH)
            .args(["clean", "--interactive"])
            .args(options)
            .output()
            .unwrap();
        assert_eq!(rejected.status.code(), Some(2), "{options:?}");
    }
    let rejected = Command::new(BIN_PATH)
        .args(["clean", "--page-size", "5"])
        .output()
        .unwrap();
    assert_eq!(rejected.status.code(), Some(2));
    assert_eq!(fs::read(&file).unwrap(), b"keep");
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
fn cli_dump_default_utf8_roundtrip_and_rules_check() {
    let dir = TempDir::new().expect("tạo tempdir");
    let dumped_path = dir.path().join("dumped_default.toml");

    // Kiểm tra đúng lệnh chuyển hướng UTF-8 qua cmd.exe (tránh UTF-16 của PowerShell 5.1).
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;

        let raw_cmd = format!(
            r#"/C ""{}" rules --dump-default > "{}"""#,
            BIN_PATH,
            dumped_path.display()
        );
        let dump_out = Command::new("cmd")
            .raw_arg(&raw_cmd)
            .output()
            .expect("chạy cmd /C --dump-default");
        assert!(
            dump_out.status.success(),
            "dump-default thất bại: {}",
            String::from_utf8_lossy(&dump_out.stderr)
        );
    }

    #[cfg(not(windows))]
    {
        let dump_out = Command::new(BIN_PATH)
            .args(["rules", "--dump-default"])
            .output()
            .expect("chạy --dump-default");
        assert!(dump_out.status.success());
        fs::write(&dumped_path, &dump_out.stdout).expect("ghi file dump");
    }

    let raw_bytes = fs::read(&dumped_path).expect("đọc file dump");
    assert!(
        !raw_bytes.starts_with(&[0xFF, 0xFE]) && !raw_bytes.starts_with(&[0xFE, 0xFF]),
        "file dump phải là UTF-8 thuần, không phải UTF-16"
    );
    let content = String::from_utf8(raw_bytes).expect("file dump phải là UTF-8 hợp lệ");
    assert!(
        !content.contains("Đang dùng rules:"),
        "--dump-default phải xuất TOML thuần trên stdout"
    );
    assert!(content.contains("version = 1"));
    assert!(content.contains("id = \"edge_cache\""));

    let check_out = Command::new(BIN_PATH)
        .args(["rules", "--check"])
        .arg(&dumped_path)
        .output()
        .expect("chạy rules --check");
    assert!(
        check_out.status.success(),
        "rules --check phải pass trên file --dump-default: {}",
        String::from_utf8_lossy(&check_out.stderr)
    );
    let stdout = String::from_utf8_lossy(&check_out.stdout);
    assert!(
        stdout.contains("Hợp lệ: 5 rule"),
        "output --check không khớp: {stdout}"
    );
}

#[cfg(windows)]
#[test]
fn cli_rules_check_and_dry_run_report_ce12_reparse_skipped_roots() {
    let base = TempDir::new().expect("tạo tempdir chính");
    let outside = TempDir::new().expect("tạo tempdir ngoài");

    let outside_profile_cache = outside.path().join("Default").join("Cache");
    fs::create_dir_all(&outside_profile_cache).expect("tạo cache ngoài");
    fs::write(outside_profile_cache.join("secret.dat"), b"do_not_touch").expect("ghi file ngoài");

    let direct_junction = base.path().join("direct_link");
    create_junction(&direct_junction, outside.path());

    let wild_junction = base.path().join("wild_link");
    create_junction(&wild_junction, outside.path());

    let rules_file = base.path().join("ce12_rules.toml");
    let toml_content = format!(
        "version = 1\n\n\
         [[rule]]\n\
         id = \"direct_ce12\"\n\
         name = \"Direct CE12\"\n\
         path = '{}'\n\n\
         [[rule]]\n\
         id = \"wild_ce12\"\n\
         name = \"Wild CE12\"\n\
         path = '{}\\*\\Cache'\n",
        direct_junction.join("Default").join("Cache").display(),
        wild_junction.display(),
    );
    fs::write(&rules_file, toml_content).expect("ghi file rules CE12");

    // 1. CLI `rules --check` phải pass validate (không chuẩn hóa xuyên junction) và hiển thị rõ root bị bỏ qua.
    let check_out = Command::new(BIN_PATH)
        .args(["rules", "--check"])
        .arg(&rules_file)
        .output()
        .expect("chạy rules --check");
    assert!(
        check_out.status.success(),
        "rules --check phải exit 0 với rule dính reparse ngoài vùng cấm: {}",
        String::from_utf8_lossy(&check_out.stderr)
    );
    let check_stdout = String::from_utf8_lossy(&check_out.stdout);
    assert!(
        check_stdout.contains("[direct_ce12]") && check_stdout.contains("[wild_ce12]"),
        "rules --check phải liệt kê cả 2 root bị bỏ qua: {check_stdout}"
    );
    assert!(
        check_stdout.contains("symlink/junction"),
        "rules --check phải nêu rõ lý do symlink/junction: {check_stdout}"
    );

    // 2. CLI `rules --rules <file>` cũng phải hiện rõ root bị bỏ qua.
    let list_out = Command::new(BIN_PATH)
        .args(["rules", "--rules"])
        .arg(&rules_file)
        .output()
        .expect("chạy rules --rules");
    assert!(list_out.status.success());
    let list_stdout = String::from_utf8_lossy(&list_out.stdout);
    assert!(
        list_stdout.contains("Root bị bỏ qua:") && list_stdout.contains("symlink/junction"),
        "cleanup rules phải hiện lý do bỏ qua CE12: {list_stdout}"
    );

    // 3. CLI `clean --rules <file>` (dry-run) không được thấy file ngoài junction.
    let clean_out = Command::new(BIN_PATH)
        .args(["clean", "--rules"])
        .arg(&rules_file)
        .output()
        .expect("chạy clean dry-run");
    assert!(
        clean_out.status.success(),
        "clean dry-run thất bại: {}",
        String::from_utf8_lossy(&clean_out.stderr)
    );
    let clean_stdout = String::from_utf8_lossy(&clean_out.stdout);
    assert!(
        clean_stdout.contains("TỔNG SẼ XÓA: 0 file, 0 B"),
        "clean dry-run tuyệt đối không được liệt kê file ngoài junction: {clean_stdout}"
    );
    assert!(
        clean_stdout.contains("[direct_ce12]") && clean_stdout.contains("[wild_ce12]"),
        "clean dry-run phải báo rõ các root bị bỏ qua: {clean_stdout}"
    );
}

#[test]
fn cli_rules_check_rejects_invalid_config_with_all_errors() {
    let dir = TempDir::new().expect("tạo tempdir");
    let bad_file = dir.path().join("bad.toml");
    let bad_toml = r#"
version = 2

[[rule]]
id = "Bad-Id"
name = "Bad"
path = 'relative\dir'

[[rule]]
id = "root_bad"
name = "Root"
path = 'C:\'

[[rule]]
id = "wild_bad"
name = "Wild"
path = '%LOCALAPPDATA%\Google\Chrome\User Data\Pro*\Cache'
"#;
    fs::write(&bad_file, bad_toml).expect("ghi bad.toml");

    let out = Command::new(BIN_PATH)
        .args(["rules", "--check"])
        .arg(&bad_file)
        .output()
        .expect("chạy rules --check bad.toml");
    assert!(!out.status.success(), "file lỗi phải trả exit code khác 0");

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("version = 2"),
        "thiếu lỗi version: {stderr}"
    );
    assert!(stderr.contains("Bad-Id"), "thiếu lỗi id: {stderr}");
    assert!(stderr.contains("root_bad"), "thiếu lỗi root_bad: {stderr}");
    assert!(stderr.contains("wild_bad"), "thiếu lỗi wild_bad: {stderr}");
}

#[cfg(windows)]
#[test]
fn cli_large_files_end_to_end_classification_skips_and_read_only() {
    use std::fs::FileTimes;
    use std::io::Write;
    use std::time::{Duration, SystemTime};

    let base = TempDir::new().expect("tạo tempdir chính");
    let outside = TempDir::new().expect("tạo tempdir ngoài");

    let now = SystemTime::now();
    let old = now - Duration::from_secs(48 * 3600);
    let fresh = now - Duration::from_secs(60);

    let write_timed = |path: &Path, len: usize, mtime: SystemTime| {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("tạo thư mục cha");
        }
        let file = fs::File::create(path).expect("tạo file");
        (&file).write_all(&vec![b'a'; len]).expect("ghi file");
        file.set_times(FileTimes::new().set_modified(mtime))
            .expect("đặt mtime");
    };

    let fake_win = base.path().join("Windows");
    let fake_installer = fake_win.join("Installer");
    let fake_local = base.path().join("UserLocal");
    let fake_temp = fake_local.join("Temp");
    let fake_onedrive = base.path().join("OneDrive");

    let installer_file = fake_installer.join("sample.msi");
    let vdi_in_temp = fake_temp.join("disk.vdi");
    let old_exe_in_temp = fake_temp.join("old_installer.exe");
    let fresh_exe_in_temp = fake_temp.join("fresh_installer.exe");
    let onedrive_video = fake_onedrive.join("Nested").join("cloud_movie.mp4");

    write_timed(&installer_file, 8192, old);
    write_timed(&vdi_in_temp, 8192, old);
    write_timed(&old_exe_in_temp, 8192, old);
    write_timed(&fresh_exe_in_temp, 8192, fresh);
    write_timed(&onedrive_video, 8192, old);

    write_timed(&outside.path().join("outside_huge.mp4"), 8192, old);
    let junction = base.path().join("ext_link");
    create_junction(&junction, outside.path());

    let before_mtime = fs::symlink_metadata(&old_exe_in_temp)
        .expect("meta trước")
        .modified()
        .ok();

    let out = Command::new(BIN_PATH)
        .args(["large-files", "--path"])
        .arg(base.path())
        .args(["--min-size", "4KiB", "--top", "5", "--verbose"])
        .env("SystemRoot", &fake_win)
        .env("LOCALAPPDATA", &fake_local)
        .env("TEMP", &fake_temp)
        .env("OneDrive", &fake_onedrive)
        .env_remove("OneDriveConsumer")
        .env_remove("OneDriveCommercial")
        .output()
        .expect("chạy cleanup large-files");

    assert!(
        out.status.success(),
        "large-files thất bại: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);

    assert!(
        stdout.contains("kích thước logic"),
        "thiếu nhãn logic: {stdout}"
    );
    assert!(stdout.contains("(logic)"), "thiếu hậu tố (logic): {stdout}");
    assert!(
        stdout.contains("thiếu dữ liệu handle không có nghĩa là file đang rảnh"),
        "thiếu cảnh báo handle: {stdout}"
    );
    assert!(
        stdout.contains("sample.msi"),
        "thiếu file Windows Installer: {stdout}"
    );
    assert!(
        stdout.contains("disk.vdi"),
        "thiếu file .vdi trong Temp: {stdout}"
    );
    assert!(
        stdout.contains("old_installer.exe"),
        "thiếu bộ cài .exe cũ trong Temp: {stdout}"
    );
    assert!(
        stdout.contains("fresh_installer.exe"),
        "thiếu file Temp mới: {stdout}"
    );
    assert!(
        !stdout.contains("cloud_movie.mp4"),
        "không được liệt kê file bên trong OneDrive: {stdout}"
    );
    assert!(
        !stdout.contains("outside_huge.mp4"),
        "không được liệt kê file bên ngoài junction: {stdout}"
    );
    assert!(
        stdout.contains("1 thư mục OneDrive"),
        "thiếu thống kê OneDrive: {stdout}"
    );
    assert!(
        stdout.contains("1 reparse/junction/symlink"),
        "thiếu thống kê junction: {stdout}"
    );

    // Xác minh vị trí nhóm đúng theo tiêu đề mục [1]..[4]
    let pos_g1 = stdout.find("[1]").expect("nhóm 1");
    let pos_g2 = stdout.find("[2]").expect("nhóm 2");
    let pos_g3 = stdout.find("[3]").expect("nhóm 3");
    let pos_g4 = stdout.find("[4]").expect("nhóm 4");

    let pos_msi = stdout.find("sample.msi").expect("sample.msi");
    let pos_vdi = stdout.find("disk.vdi").expect("disk.vdi");
    let pos_old = stdout.find("old_installer.exe").expect("old_installer.exe");
    let pos_fresh = stdout
        .find("fresh_installer.exe")
        .expect("fresh_installer.exe");

    assert!(
        pos_g1 < pos_msi && pos_msi < pos_g2,
        "sample.msi phải ở nhóm 1"
    );
    assert!(
        pos_g2 < pos_vdi && pos_vdi < pos_g3,
        "disk.vdi phải ở nhóm 2"
    );
    assert!(
        pos_g3 < pos_old && pos_old < pos_g4,
        "old_installer.exe phải ở nhóm 3"
    );
    assert!(pos_g4 < pos_fresh, "fresh_installer.exe phải ở nhóm 4");

    // Chỉ đọc: file giữ nguyên, mtime không đổi
    assert!(old_exe_in_temp.exists() && installer_file.exists() && vdi_in_temp.exists());
    let after_mtime = fs::symlink_metadata(&old_exe_in_temp)
        .expect("meta sau")
        .modified()
        .ok();
    assert_eq!(before_mtime, after_mtime);
}

#[cfg(windows)]
#[test]
fn cli_large_files_rejects_non_system_drive_unc_rules_yes_and_invalid_system_drive() {
    let other_drive = Command::new(BIN_PATH)
        .args(["large-files", "--path", r"G:\My Drive"])
        .output()
        .expect("chạy large-files với ổ G:");
    assert!(!other_drive.status.success());
    let stderr_g = String::from_utf8_lossy(&other_drive.stderr);
    assert!(
        stderr_g.contains("ổ hệ thống"),
        "phải báo rõ chỉ hỗ trợ ổ hệ thống: {stderr_g}"
    );

    let unc = Command::new(BIN_PATH)
        .args(["large-files", "--path", r"\\server\share"])
        .output()
        .expect("chạy large-files với UNC");
    assert!(!unc.status.success());

    let device = Command::new(BIN_PATH)
        .args(["large-files", "--path", r"\\.\C:"])
        .output()
        .expect("chạy large-files với device path");
    assert!(!device.status.success());

    let with_yes = Command::new(BIN_PATH)
        .args(["large-files", "--yes"])
        .output()
        .expect("chạy large-files --yes");
    assert!(!with_yes.status.success());

    let with_rules = Command::new(BIN_PATH)
        .args(["large-files", "--rules", "dummy.toml"])
        .output()
        .expect("chạy large-files --rules");
    assert!(!with_rules.status.success());
    let stderr_rules = String::from_utf8_lossy(&with_rules.stderr);
    assert!(
        stderr_rules.contains("--rules"),
        "phải báo lỗi rõ khi truyền --rules cho large-files: {stderr_rules}"
    );

    let bad_sys_drive = Command::new(BIN_PATH)
        .args(["large-files"])
        .env("SystemDrive", "")
        .output()
        .expect("chạy large-files với SystemDrive rỗng");
    assert!(!bad_sys_drive.status.success());
    let stderr_sd = String::from_utf8_lossy(&bad_sys_drive.stderr);
    assert!(
        stderr_sd.contains("SystemDrive"),
        "phải báo lỗi rõ khi thiếu SystemDrive hợp lệ: {stderr_sd}"
    );
}

#[test]
fn cli_scan_and_clean_dry_run_snapshot_behavior_preserved() {
    let dir = TempDir::new().expect("tạo tempdir");
    let target_dir = dir.path().join("sample_cache");
    fs::create_dir_all(&target_dir).expect("tạo sample_cache");
    fs::write(target_dir.join("a.tmp"), vec![b'x'; 128]).expect("ghi a.tmp");
    fs::write(target_dir.join("b.tmp"), vec![b'y'; 256]).expect("ghi b.tmp");

    let rules_path = dir.path().join("snap_rules.toml");
    let toml_text = format!(
        "version = 1\n\n\
         [[rule]]\n\
         id = \"sample_cache\"\n\
         name = \"Sample Cache\"\n\
         path = '{}'\n\
         min_age_days = 0\n",
        target_dir.display()
    );
    fs::write(&rules_path, toml_text).expect("ghi rules");

    let scan_out = Command::new(BIN_PATH)
        .args(["scan", "--rules"])
        .arg(&rules_path)
        .output()
        .expect("chạy cleanup scan");
    assert!(scan_out.status.success());
    let scan_stdout = String::from_utf8_lossy(&scan_out.stdout);
    assert!(scan_stdout.contains("Đang dùng rules:"));
    assert!(scan_stdout.contains("Sample Cache"));
    assert!(scan_stdout.contains("TỔNG"));
    assert!(scan_stdout.contains("384 B"));

    let clean_out = Command::new(BIN_PATH)
        .args(["clean", "--rules"])
        .arg(&rules_path)
        .output()
        .expect("chạy cleanup clean dry-run");
    assert!(clean_out.status.success());
    let clean_stdout = String::from_utf8_lossy(&clean_out.stdout);
    assert!(clean_stdout.contains("[DRY-RUN] Chưa xóa file nào."));
    assert!(clean_stdout.contains("TỔNG SẼ XÓA: 2 file, 384 B"));
    assert!(clean_stdout.contains("Chạy lại với --yes để xóa"));
    assert!(
        target_dir.join("a.tmp").exists() && target_dir.join("b.tmp").exists(),
        "dry-run không được xóa file"
    );
}
