use std::collections::HashSet;
use std::fmt;
use std::io;
use std::process::{Command, Output};

/// Các lỗi có thể xảy ra khi truy vấn danh sách tiến trình đang chạy từ `tasklist`.
/// Tách rõ 3 nhóm lỗi để caller xử lý fail-closed minh bạch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessQueryError {
    /// Không khởi chạy được lệnh `tasklist` (thiếu file thực thi, lỗi I/O...).
    SpawnFailed(String),
    /// `tasklist` kết thúc với mã thoát khác 0.
    NonZeroExit { code: Option<i32>, stderr: String },
    /// Đầu ra của `tasklist` trống hoặc không thể parse/xác thực đúng chuẩn CSV 5 cột.
    InvalidOutput(String),
}

impl fmt::Display for ProcessQueryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProcessQueryError::SpawnFailed(err) => {
                write!(f, "không chạy được lệnh tasklist: {err}")
            }
            ProcessQueryError::NonZeroExit { code, stderr } => {
                let code_str = code
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| "không xác định".to_string());
                if stderr.is_empty() {
                    write!(f, "tasklist thoát với mã lỗi {code_str}")
                } else {
                    write!(f, "tasklist thoát với mã lỗi {code_str}: {stderr}")
                }
            }
            ProcessQueryError::InvalidOutput(detail) => {
                write!(f, "đầu ra tasklist không hợp lệ: {detail}")
            }
        }
    }
}

impl std::error::Error for ProcessQueryError {}

/// Lấy danh sách tên tiến trình đang chạy (chỉ đọc) bằng `tasklist /FO CSV /NH`.
pub fn running_processes() -> Result<HashSet<String>, ProcessQueryError> {
    let output = Command::new("tasklist")
        .args(["/FO", "CSV", "/NH"])
        .output();
    interpret_tasklist_output(output)
}

/// Chuyển đổi kết quả chạy `Command::output` thành tập tiến trình đã xác thực.
pub(crate) fn interpret_tasklist_output(
    output: io::Result<Output>,
) -> Result<HashSet<String>, ProcessQueryError> {
    let output = output.map_err(|err| ProcessQueryError::SpawnFailed(err.to_string()))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(ProcessQueryError::NonZeroExit {
            code: output.status.code(),
            stderr,
        });
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_tasklist_csv(&stdout)
}

/// Parse và xác thực đầu ra của `tasklist /FO CSV /NH`.
///
/// Mỗi dòng hợp lệ phải có đúng 5 cột CSV:
/// `"Image Name","PID","Session Name","Session#","Mem Usage"`.
/// Cột 0 phải không rỗng và cột 1 (PID) phải là số nguyên không âm.
/// Tên tiến trình trả về được chuẩn hóa chữ thường ASCII.
pub fn parse_tasklist_csv(output: &str) -> Result<HashSet<String>, ProcessQueryError> {
    let mut processes = HashSet::new();
    let mut non_empty_lines = 0usize;

    for (line_idx, raw_line) in output.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        non_empty_lines += 1;

        let fields = parse_csv_line(line).map_err(|detail| {
            ProcessQueryError::InvalidOutput(format!("dòng {}: {detail}", line_idx + 1))
        })?;

        if fields.len() != 5 {
            return Err(ProcessQueryError::InvalidOutput(format!(
                "dòng {} có {} cột (mong đợi đúng 5 cột CSV)",
                line_idx + 1,
                fields.len()
            )));
        }

        let image_name = fields[0].trim();
        if image_name.is_empty() {
            return Err(ProcessQueryError::InvalidOutput(format!(
                "dòng {} có tên tiến trình rỗng",
                line_idx + 1
            )));
        }

        let pid = fields[1].trim();
        if pid.parse::<u32>().is_err() {
            return Err(ProcessQueryError::InvalidOutput(format!(
                "dòng {} có PID không hợp lệ: '{pid}'",
                line_idx + 1
            )));
        }

        processes.insert(image_name.to_ascii_lowercase());
    }

    if non_empty_lines == 0 {
        return Err(ProcessQueryError::InvalidOutput(
            "đầu ra rỗng, không có dòng tiến trình nào".to_string(),
        ));
    }

    Ok(processes)
}

/// Parse 1 dòng CSV nghiêm ngặt (hỗ trợ dấu ngoặc kép `""`, dấu phẩy bên trong chuỗi ngoặc kép).
fn parse_csv_line(line: &str) -> Result<Vec<String>, String> {
    let mut fields = Vec::new();
    let mut chars = line.chars().peekable();

    loop {
        let mut field = String::new();
        match chars.peek() {
            Some('"') => {
                chars.next(); // tiêu thụ dấu " mở
                let mut closed = false;
                while let Some(c) = chars.next() {
                    if c == '"' {
                        if chars.peek() == Some(&'"') {
                            chars.next();
                            field.push('"');
                        } else {
                            closed = true;
                            break;
                        }
                    } else {
                        field.push(c);
                    }
                }
                if !closed {
                    return Err("thiếu dấu ngoặc kép đóng".to_string());
                }
                match chars.next() {
                    Some(',') => {
                        fields.push(field);
                        continue;
                    }
                    None => {
                        fields.push(field);
                        break;
                    }
                    Some(extra) => {
                        return Err(format!("ký tự thừa '{extra}' sau dấu ngoặc kép đóng"));
                    }
                }
            }
            Some(_) => {
                let mut hit_comma = false;
                for c in chars.by_ref() {
                    if c == ',' {
                        hit_comma = true;
                        break;
                    }
                    if c == '"' {
                        return Err(
                            "dấu ngoặc kép xuất hiện giữa trường không bọc ngoặc".to_string()
                        );
                    }
                    field.push(c);
                }
                fields.push(field);
                if hit_comma {
                    continue;
                }
                break;
            }
            None => {
                fields.push(field);
                break;
            }
        }
    }

    Ok(fields)
}

/// Tìm các tên tiến trình trong `watch_list` đang xuất hiện trong `running` (không phân biệt hoa/thường ASCII).
pub fn find_running_matches(watch_list: &[String], running: &HashSet<String>) -> Vec<String> {
    watch_list
        .iter()
        .filter(|expected| {
            running
                .iter()
                .any(|active| active.eq_ignore_ascii_case(expected))
        })
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::io;
    use std::process::{ExitStatus, Output};

    use super::{
        ProcessQueryError, find_running_matches, interpret_tasklist_output, parse_tasklist_csv,
    };

    #[cfg(windows)]
    fn exit_status_from_code(code: u32) -> ExitStatus {
        use std::os::windows::process::ExitStatusExt;
        ExitStatus::from_raw(code)
    }

    #[cfg(not(windows))]
    fn exit_status_from_code(code: i32) -> ExitStatus {
        use std::os::unix::process::ExitStatusExt;
        ExitStatus::from_raw(code << 8)
    }

    #[test]
    fn parse_tasklist_csv_parses_sample_output_with_commas_and_spaces() {
        let sample = concat!(
            "\"System Idle Process\",\"0\",\"Services\",\"0\",\"8 K\"\r\n",
            "\"Registry\",\"320\",\"Services\",\"0\",\"55,972 K\"\r\n",
            "\"CHROME.EXE\",\"12345\",\"Console\",\"1\",\"210,456 K\"\r\n",
            "\"msedge.exe\",\"6789\",\"Console\",\"1\",\"98,120 K\"\r\n",
            "\r\n",
            "\"Code.exe\",\"4242\",\"Console\",\"1\",\"1,024,512 K\"\r\n",
        );

        let procs = parse_tasklist_csv(sample).expect("parse CSV mẫu phải thành công");
        assert_eq!(procs.len(), 5);
        assert!(procs.contains("system idle process"));
        assert!(procs.contains("registry"));
        assert!(procs.contains("chrome.exe"));
        assert!(procs.contains("msedge.exe"));
        assert!(procs.contains("code.exe"));
    }

    #[test]
    fn parse_tasklist_csv_rejects_empty_or_malformed_output() {
        assert!(matches!(
            parse_tasklist_csv(""),
            Err(ProcessQueryError::InvalidOutput(_))
        ));
        assert!(matches!(
            parse_tasklist_csv("   \r\n  \n"),
            Err(ProcessQueryError::InvalidOutput(_))
        ));
        assert!(matches!(
            parse_tasklist_csv("INFO: No tasks are running which match the specified criteria."),
            Err(ProcessQueryError::InvalidOutput(_))
        ));
        assert!(matches!(
            parse_tasklist_csv("\"chrome.exe\",\"not_a_pid\",\"Console\",\"1\",\"10 K\""),
            Err(ProcessQueryError::InvalidOutput(_))
        ));
        assert!(matches!(
            parse_tasklist_csv("\"chrome.exe\",\"123\",\"Console\",\"1\""),
            Err(ProcessQueryError::InvalidOutput(_))
        ));
        assert!(matches!(
            parse_tasklist_csv("\"chrome.exe,\"123\",\"Console\",\"1\",\"10 K\""),
            Err(ProcessQueryError::InvalidOutput(_))
        ));
    }

    #[test]
    fn interpret_tasklist_output_separates_spawn_nonzero_and_invalid_errors() {
        let spawn_err = interpret_tasklist_output(Err(io::Error::new(
            io::ErrorKind::NotFound,
            "tasklist not found",
        )));
        assert!(matches!(spawn_err, Err(ProcessQueryError::SpawnFailed(_))));

        let nonzero = interpret_tasklist_output(Ok(Output {
            status: exit_status_from_code(1),
            stdout: Vec::new(),
            stderr: b"ERROR: Access is denied.".to_vec(),
        }));
        assert!(matches!(
            nonzero,
            Err(ProcessQueryError::NonZeroExit { code: Some(1), .. })
        ));

        let bad_csv = interpret_tasklist_output(Ok(Output {
            status: exit_status_from_code(0),
            stdout: b"garbage output without csv".to_vec(),
            stderr: Vec::new(),
        }));
        assert!(matches!(bad_csv, Err(ProcessQueryError::InvalidOutput(_))));
    }

    #[test]
    fn find_running_matches_is_ascii_case_insensitive() {
        let running = HashSet::from(["CHROME.EXE".to_string(), "explorer.exe".to_string()]);
        let matches = find_running_matches(&["chrome.exe".to_string()], &running);
        assert_eq!(matches, vec!["chrome.exe"]);

        let none = find_running_matches(&["msedge.exe".to_string()], &running);
        assert!(none.is_empty());
    }
}
