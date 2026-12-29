#![cfg(unix)]

use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
    process::{Child, ChildStdout, Command, Stdio},
    time::{Duration, UNIX_EPOCH},
};

mod common;

struct Client {
    child: Child,
    output: BufReader<ChildStdout>,
}

impl Client {
    fn new(root: &Path) -> Self {
        Self::start(root, None)
    }

    fn start(root: &Path, write: Option<&Path>) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_git-mcp"));
        if let Some(write) = write {
            command.arg("--allow-write").arg(write).env("HOME", root);
        }
        let mut child = command
            .env("PATH", common::fixture_path())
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

fn scoped_snapshot(client: &mut Client, root: &Path, scope: &str, paths: &[&str]) -> Value {
    let reply = client.call(
        "repo_snapshot",
        json!({"directory":root,"scope":scope,"paths":paths,"token_only":true}),
    );
    assert_ne!(reply["isError"], true, "{reply}");
    reply["structuredContent"]["snapshot"].clone()
}

fn scoped_validate(
    client: &mut Client,
    root: &Path,
    token: &Value,
    scope: &str,
    paths: &[&str],
) -> Value {
    let reply = client.call(
        "repo_validate_snapshot",
        json!({"directory":root,"snapshot":token,"scope":scope,"paths":paths}),
    );
    assert_ne!(reply["isError"], true, "{reply}");
    reply["structuredContent"].clone()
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
fn scoped_snapshots_distinguish_index_worktree_and_unrelated_paths() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    git(root, &["init", "-b", "main"]);
    fs::write(root.join("selected"), "baseline").unwrap();
    fs::write(root.join("other"), "baseline").unwrap();
    git(root, &["add", "selected", "other"]);
    git(root, &["commit", "-m", "baseline"]);
    let mut client = Client::new(root);
    let staged = scoped_snapshot(&mut client, root, "staged", &["selected"]);
    let all = scoped_snapshot(&mut client, root, "all", &["selected"]);
    assert!(staged.is_string() && all.is_string());
    let index = fs::read(root.join(".git/index")).unwrap();

    fs::write(root.join("other"), "outside").unwrap();
    fs::write(root.join("untracked"), "outside").unwrap();
    assert_eq!(
        scoped_validate(&mut client, root, &staged, "staged", &["selected"])["valid"],
        true
    );
    assert_eq!(
        scoped_validate(&mut client, root, &all, "all", &["selected"])["valid"],
        true
    );
    assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);

    fs::write(root.join("selected"), "working!").unwrap();
    assert_eq!(
        scoped_validate(&mut client, root, &staged, "staged", &["selected"])["valid"],
        true
    );
    assert_eq!(
        scoped_validate(&mut client, root, &all, "all", &["selected"])["valid"],
        false
    );

    git(root, &["add", "selected"]);
    assert_eq!(
        scoped_validate(&mut client, root, &staged, "staged", &["selected"])["valid"],
        false
    );
}

#[test]
fn scoped_snapshot_hashes_clean_files_with_restored_timestamps() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    git(root, &["init", "-b", "main"]);
    let file = root.join("selected");
    fs::write(&file, "original").unwrap();
    let timestamp = UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    fs::File::open(&file)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(timestamp))
        .unwrap();
    git(root, &["add", "selected"]);
    git(root, &["commit", "-m", "baseline"]);
    let mut client = Client::new(root);
    let token = scoped_snapshot(&mut client, root, "all", &["selected"]);
    fs::write(&file, "changed!").unwrap();
    fs::File::open(&file)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(timestamp))
        .unwrap();
    assert_eq!(
        scoped_validate(&mut client, root, &token, "all", &["selected"])["valid"],
        false
    );
}

#[test]
fn scoped_tokens_are_bound_to_scope_paths_checkout_and_head() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path().join("repo");
    fs::create_dir(&root).unwrap();
    git(&root, &["init", "-b", "main"]);
    fs::write(root.join("selected"), "baseline").unwrap();
    git(&root, &["add", "selected"]);
    git(&root, &["commit", "-m", "baseline"]);
    let linked = fixture.path().join("linked");
    git(
        &root,
        &["worktree", "add", "--detach", linked.to_str().unwrap()],
    );
    git(
        &root,
        &["config", "gpg.program", "/nonexistent-test-signing-program"],
    );
    let mut client = Client::start(fixture.path(), Some(&root));
    let token = scoped_snapshot(&mut client, &root, "staged", &["selected"]);

    for args in [
        json!({"directory":root,"snapshot":token}),
        json!({"directory":root,"snapshot":token,"scope":"all","paths":["selected"]}),
        json!({"directory":root,"snapshot":token,"scope":"staged","paths":["other"]}),
        json!({"directory":linked,"snapshot":token,"scope":"staged","paths":["selected"]}),
    ] {
        let reply = client.call("repo_validate_snapshot", args);
        assert!(
            reply["isError"] == true || reply["structuredContent"]["valid"] == false,
            "{reply}"
        );
    }
    let commit = client.call(
        "git_commit",
        json!({"directory":root,"message":"test: reject scoped snapshot","expected_snapshot":token}),
    );
    assert_eq!(commit["isError"], true, "{commit}");
    let error = &commit["structuredContent"]["error"];
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("Scoped snapshot is for review only"),
        "{error}"
    );
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("scope all and no paths")
    );
    let full = client.call("repo_snapshot", json!({"directory":root,"token_only":true}));
    let full_token = &full["structuredContent"]["snapshot"];
    fs::write(root.join("other"), "changed after snapshot").unwrap();
    let drift = client.call(
        "git_commit",
        json!({"directory":root,"message":"test: reject drift","expected_snapshot":full_token}),
    );
    assert!(
        drift["structuredContent"]["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Checkout snapshot changed")
    );

    git(&root, &["commit", "--allow-empty", "-m", "advance"]);
    assert_eq!(
        scoped_validate(&mut client, &root, &token, "staged", &["selected"])["valid"],
        false
    );

    for paths in [
        json!([]),
        json!(["../escape"]),
        json!(["/absolute"]),
        json!(vec!["selected"; 65]),
    ] {
        let reply = client.call(
            "repo_snapshot",
            json!({"directory":root,"scope":"all","paths":paths}),
        );
        assert_eq!(reply["isError"], true, "{reply}");
    }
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

#[test]
fn inventories_report_selected_staged_paths_without_token_only() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    git(root, &["init", "-b", "main"]);
    fs::create_dir(root.join("selected")).unwrap();
    fs::write(root.join("selected/file"), "staged").unwrap();
    fs::write(root.join("other"), "staged").unwrap();
    git(root, &["add", "selected/file", "other"]);
    fs::write(root.join("selected/file"), "unstaged").unwrap();
    fs::write(root.join("selected/new"), "untracked").unwrap();

    let mut client = Client::new(root);
    let full = client.snapshot(root);
    assert_eq!(full["status"]["staged"], 2);
    assert_eq!(full["status"]["unstaged"], 1);
    let staged = client.call(
        "repo_snapshot",
        json!({"directory":root,"scope":"staged","paths":["selected"]}),
    );
    assert_ne!(staged["isError"], true, "{staged}");
    let staged = &staged["structuredContent"];
    assert_eq!(staged["status"]["staged"], 1);
    assert_eq!(staged["status"]["unstaged"], 0);
    assert_eq!(staged["changed_paths"], json!(["selected/file"]));
    assert_eq!(staged["truncated"], false);

    let all = client.call(
        "repo_snapshot",
        json!({"directory":root,"scope":"all","paths":["selected"]}),
    );
    assert_ne!(all["isError"], true, "{all}");
    let paths = all["structuredContent"]["changed_paths"]
        .as_array()
        .unwrap();
    assert!(paths.contains(&json!("selected/file")));
    assert!(paths.contains(&json!("selected/new")));
    assert!(!paths.contains(&json!("other")));
}

#[test]
fn snapshots_respect_replaced_head_after_warming_tree_cache() {
    let fixture = tempfile::tempdir().unwrap();
    let root = fixture.path();
    git(root, &["init", "-b", "main"]);
    fs::write(root.join("selected"), "original").unwrap();
    git(root, &["add", "selected"]);
    git(root, &["commit", "-m", "original"]);
    fs::write(root.join("selected"), "replacement").unwrap();
    git(root, &["add", "selected"]);
    git(root, &["commit", "-m", "replacement"]);
    git(root, &["reset", "--hard", "HEAD~1"]);

    let mut client = Client::new(root);
    let full = client.snapshot(root);
    let scoped = scoped_snapshot(&mut client, root, "staged", &["selected"]);
    git(root, &["replace", "HEAD", "HEAD@{1}"]);
    assert_eq!(client.validate(root, &full["snapshot"])["valid"], false);
    assert_eq!(
        scoped_validate(&mut client, root, &scoped, "staged", &["selected"])["valid"],
        false
    );
    git(root, &["replace", "-d", "HEAD"]);
    assert_eq!(client.validate(root, &full["snapshot"])["valid"], true);
    assert_eq!(
        scoped_validate(&mut client, root, &scoped, "staged", &["selected"])["valid"],
        true
    );
}
