use std::fs;
use std::path::Path;
use std::process::Command;

use tempfile::TempDir;

const BIN_PATH: &str = env!("CARGO_BIN_EXE_cleanup");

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
