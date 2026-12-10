use std::env;
use std::ffi::OsString;
use std::io::{self, Error, ErrorKind};
use std::path::PathBuf;
use std::process::Command;

fn main() -> io::Result<()> {
    let source = "src/disk_usage_windows.cs";
    println!("cargo:rerun-if-changed={source}");
    println!("cargo:rerun-if-env-changed=SystemRoot");

    let out = env::var_os("OUT_DIR").ok_or_else(|| Error::other("Cargo did not set OUT_DIR"))?;
    let windows = env::var_os("SystemRoot")
        .ok_or_else(|| Error::other("The disk usage reader requires Windows .NET Framework"))?;
    let framework = PathBuf::from(windows).join("Microsoft.NET");
    let compiler = ["Framework64", "Framework"]
        .iter()
        .map(|dir| framework.join(dir).join(r"v4.0.30319\csc.exe"))
        .find(|path| path.is_file())
        .ok_or_else(|| Error::new(ErrorKind::NotFound, "Missing .NET Framework 4.x csc.exe"))?;

    let mut output = OsString::from("/out:");
    output.push(PathBuf::from(out).join("disk_usage_windows.dll"));
    let status = Command::new(compiler)
        .args(["/nologo", "/target:library", "/optimize+"])
        .arg(output)
        .arg(
            env::current_dir()?
                .join("src")
                .join("disk_usage_windows.cs"),
        )
        .status()?;
    if !status.success() {
        return Err(Error::other(
            "Could not compile the Windows disk usage reader",
        ));
    }
    Ok(())
}
