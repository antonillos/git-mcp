#![cfg(unix)]

use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
    process::{Child, ChildStdout, Command, Stdio},
};

struct Client {
    child: Child,
    output: BufReader<ChildStdout>,
}

impl Client {
    fn new(root: &Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_git-mcp"))
            .arg("--root")
            .arg(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let mut client = Self { child, output };
        let response = client.request(
            "initialize",
            json!({
                "protocolVersion":"2025-06-18","capabilities":{},
                "clientInfo":{"name":"snapshot-test","version":"1"}
            }),
        );
        assert!(response["result"].is_object(), "{response}");
        client.write(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
        client
    }

    fn write(&mut self, message: Value) {
        writeln!(self.child.stdin.as_mut().unwrap(), "{message}").unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.write(json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}));
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }

    fn call(&mut self, tool: &str, args: Value) -> Value {
        self.request("tools/call", json!({"name":tool,"arguments":args}))["result"].clone()
    }

    fn snapshot(&mut self, root: &Path) -> Value {
        let reply = self.call("repo_snapshot", json!({"directory":root}));
        assert_ne!(reply["isError"], true, "{reply}");
        reply["structuredContent"].clone()
    }

    fn validate(&mut self, root: &Path, snapshot: &Value) -> Value {
        let reply = self.call(
            "repo_validate_snapshot",
            json!({"directory":root,"snapshot":snapshot}),
        );
        assert_ne!(reply["isError"], true, "{reply}");
        reply["structuredContent"].clone()
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        let _ = self.child.wait();
    }
}

fn git(root: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args([
            "-c",
            "user.name=Snapshot",
            "-c",
            "user.email=snapshot@example.invalid",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[test]
fn snapshots_capture_raw_content_and_keep_the_index_intact() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    git(root, &["init", "-b", "main"]);
    let mut first = Client::new(root);
    let initial = first.snapshot(root);
    assert_eq!(initial["head"], Value::Null);
    assert_eq!(initial["branch"], "main");
    assert_eq!(initial["status"]["changed"], 0);

    fs::write(root.join(".gitignore"), "ignored\n").unwrap();
    fs::write(root.join("tracked"), "staged").unwrap();
    git(root, &["add", ".gitignore", "tracked"]);
    fs::write(root.join("tracked"), "dirty1").unwrap();
    fs::write(root.join("new"), [0, 1, 255]).unwrap();
    let index = fs::read(root.join(".git/index")).unwrap();
    let snapshot = first.snapshot(root);
    let token = &snapshot["snapshot"];
    assert_eq!(snapshot["status"]["staged"], 2);
    assert_eq!(snapshot["status"]["unstaged"], 1);
    assert_eq!(snapshot["status"]["untracked"], 1);
    assert!(
        snapshot["changed_paths"]
            .as_array()
            .unwrap()
            .contains(&json!("new"))
    );

    let mut second = Client::new(root);
    fs::write(root.join("ignored"), "irrelevant").unwrap();
    assert_eq!(second.validate(root, token)["valid"], true);
    assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
    fs::write(root.join("tracked"), "dirty2").unwrap();
    let mismatch = first.validate(root, token);
    assert_eq!(mismatch["valid"], false);
    assert_eq!(mismatch["changed_paths"], json!(["tracked"]));
    assert_eq!(second.validate(root, token), json!({"valid":false}));

    fs::write(root.join("tracked"), "dirty1").unwrap();
    fs::set_permissions(root.join("tracked"), fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(first.validate(root, token)["valid"], false);
    let unchanged_worktree = first.snapshot(root);
    git(root, &["add", "tracked"]);
    assert_eq!(
        first.validate(root, &unchanged_worktree["snapshot"])["valid"],
        false
    );
}

#[test]
fn symlink_leaves_are_hashed_without_following_and_ancestors_are_rejected() {
    let fixture = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let root = fixture.path();
    git(root, &["init", "-b", "main"]);
    fs::create_dir(root.join("dir")).unwrap();
    fs::write(root.join("dir/file"), "staged").unwrap();
    git(root, &["add", "dir/file"]);
    fs::write(outside.path().join("file"), "first").unwrap();
    symlink(outside.path().join("file"), root.join("link")).unwrap();
    let mut client = Client::new(root);
    let snapshot = client.snapshot(root);
    fs::write(outside.path().join("file"), "second").unwrap();
    assert_eq!(client.validate(root, &snapshot["snapshot"])["valid"], true);

    fs::remove_dir_all(root.join("dir")).unwrap();
    symlink(outside.path(), root.join("dir")).unwrap();
    assert_eq!(
        client.call("repo_snapshot", json!({"directory":root}))["isError"],
        true
    );
    assert_eq!(
        client.call("repo_snapshot", json!({"directory":outside.path()}))["isError"],
        true
    );
    let invalid = client.call(
        "repo_validate_snapshot",
        json!({"directory":root,"snapshot":"bad"}),
    );
    assert_eq!(invalid["isError"], true);
}
