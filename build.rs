use std::process::Command;

fn main() {
    let output = build_stamp().expect("could not run the UTC date command");
    assert!(output.status.success(), "UTC date command failed");
    let date = String::from_utf8(output.stdout).expect("date must be UTF-8");
    println!("cargo:rustc-env=GIT_MCP_BUILD_DATE={}", date.trim());
    if let Some(revision) = build_revision() {
        println!("cargo:rustc-env=GIT_MCP_BUILD_REVISION={revision}");
    }
}

fn build_revision() -> Option<String> {
    use std::path::Path;

    println!("cargo:rerun-if-changed=build.rs");
    let cwd = std::env::current_dir().ok()?.canonicalize().ok()?;
    let top = git_metadata(&["--show-toplevel"])?;
    if Path::new(&top).canonicalize().ok()? != cwd {
        return None;
    }
    watch_git_metadata();
    let revision = git_metadata(&["--verify", "HEAD"])?;
    valid_revision(&revision).then_some(revision)
}

fn watch_git_metadata() {
    use std::path::Path;

    for path in ["HEAD", "packed-refs", "refs"] {
        if let Some(file) = git_metadata(&["--path-format=absolute", "--git-path", path])
            .filter(|file| Path::new(file).exists())
        {
            println!("cargo:rerun-if-changed={file}");
        }
    }
}

fn valid_revision(revision: &str) -> bool {
    matches!(revision.len(), 40 | 64) && revision.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn git_metadata(args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .arg("rev-parse")
        .args(args)
        .output()
        .ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    output
        .status
        .success()
        .then(|| text.trim_end_matches(['\r', '\n']).to_owned())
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
