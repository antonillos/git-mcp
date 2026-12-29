use std::process::Command;

#[test]
fn version_includes_utc_build_stamp() {
    let output = Command::new(env!("CARGO_BIN_EXE_git-mcp"))
        .arg("--version")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let stdout = String::from_utf8(output.stdout).unwrap();
    let prefix = format!("git-mcp {} (", env!("CARGO_PKG_VERSION"));
    let stamp = stdout
        .trim()
        .strip_prefix(&prefix)
        .unwrap()
        .strip_suffix(')')
        .unwrap();
    let parts: Vec<_> = stamp.split('.').collect();
    assert_eq!(parts.len(), 5);
    for (part, width) in parts.iter().zip([4, 2, 2, 2, 2]) {
        assert_eq!(part.len(), width);
        assert!(part.bytes().all(|byte| byte.is_ascii_digit()));
    }
}
