use std::process::Command;

fn main() {
    let output = build_stamp().expect("could not run the UTC date command");
    assert!(output.status.success(), "UTC date command failed");
    let date = String::from_utf8(output.stdout).expect("date must be UTF-8");
    println!("cargo:rustc-env=GIT_MCP_BUILD_DATE={}", date.trim());
}

#[cfg(not(windows))]
fn build_stamp() -> std::io::Result<std::process::Output> {
    Command::new("date")
        .args(["-u", "+%Y.%m.%d.%H.%M"])
        .output()
}

#[cfg(windows)]
fn build_stamp() -> std::io::Result<std::process::Output> {
    Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "[DateTime]::UtcNow.ToString('yyyy.MM.dd.HH.mm', [Globalization.CultureInfo]::InvariantCulture)",
        ])
        .output()
}
