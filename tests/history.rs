use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, Command, Stdio},
};

fn git(dir: &Path, args: &[&str]) {
    let mut command = Command::new("git");
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().to_uppercase().starts_with("GIT_") {
            command.env_remove(key);
        }
    }
    let output = command
        .current_dir(dir)
        .env("XDG_CONFIG_HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

struct Client(Child);

impl Client {
    fn new(root: &Path) -> Self {
        let child = Command::new(env!("CARGO_BIN_EXE_git-mcp"))
            .arg("--root")
            .arg(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut client = Self(child);
        client.request("initialize", json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}));
        writeln!(
            client.0.stdin.as_mut().unwrap(),
            "{}",
            json!({"jsonrpc":"2.0","method":"notifications/initialized"})
        )
        .unwrap();
        client
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        writeln!(
            self.0.stdin.as_mut().unwrap(),
            "{}",
            json!({"jsonrpc":"2.0","id":1,"method":method,"params":params})
        )
        .unwrap();
        let mut line = String::new();
        BufReader::new(self.0.stdout.as_mut().unwrap())
            .read_line(&mut line)
            .unwrap();
        serde_json::from_str(&line).unwrap()
    }

    fn call(&mut self, name: &str, args: Value) -> Value {
        self.request("tools/call", json!({"name":name,"arguments":args}))["result"].clone()
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        let _ = self.0.wait();
    }
}

#[test]
fn historical_reads_are_bounded_and_preserve_index() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().canonicalize().unwrap();
    git(&repo, &["init"]);
    fs::write(repo.join("file"), "first\nsecond\n").unwrap();
    git(&repo, &["add", "file"]);
    git(&repo, &["commit", "-m", "first commit"]);
    git(&repo, &["tag", "old"]);
    fs::write(repo.join("file"), "first\nchanged\n").unwrap();
    git(&repo, &["commit", "-am", "second commit"]);
    let index = fs::read(repo.join(".git/index")).unwrap();
    let mut client = Client::new(&repo);

    let show = client.call(
        "repo_show",
        json!({"directory":repo,"ref":"old","path":"file","start_line":2,"end_line":2}),
    );
    assert_eq!(show["structuredContent"]["output"], "second\n", "{show}");
    let patch = client.call(
        "repo_show",
        json!({"directory":repo,"ref":"HEAD","max_bytes":20}),
    );
    assert_eq!(patch["structuredContent"]["truncated"], true, "{patch}");
    assert!(
        patch["structuredContent"]["next_offset"].is_number(),
        "{patch}"
    );
    let log = client.call("repo_log", json!({"directory":repo,"limit":1}));
    let log_output = log["structuredContent"]["output"].as_str().unwrap();
    assert!(log_output.contains("second commit"), "{log}");
    assert!(!log_output.contains("first commit"), "{log}");
    let blame = client.call(
        "repo_blame",
        json!({"directory":repo,"ref":"old","path":"file","start_line":2,"end_line":2}),
    );
    assert!(
        blame["structuredContent"]["output"]
            .as_str()
            .unwrap()
            .contains("second"),
        "{blame}"
    );

    for args in [
        json!({"directory":repo,"ref":"old","path":"../file"}),
        json!({"directory":repo,"ref":"--help"}),
        json!({"directory":repo,"ref":"old","path":"file","start_line":0}),
        json!({"directory":repo,"ref":"old","unexpected":true}),
    ] {
        let result = client.call("repo_show", args);
        assert_eq!(result["isError"], true, "{result}");
    }
    assert_eq!(fs::read(repo.join(".git/index")).unwrap(), index);
}

#[test]
fn historical_file_reads_follow_replacement_refs_in_the_same_process() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().canonicalize().unwrap();
    git(&repo, &["init"]);
    fs::write(repo.join("file"), "original\n").unwrap();
    git(&repo, &["add", "file"]);
    git(&repo, &["commit", "-m", "original"]);
    git(&repo, &["tag", "original"]);
    fs::write(repo.join("file"), "replacement\n").unwrap();
    git(&repo, &["commit", "-am", "replacement"]);
    let mut client = Client::new(&repo);
    let args = json!({"directory":repo,"ref":"original","path":"file"});

    let original = client.call("repo_show", args.clone());
    assert_eq!(
        original["structuredContent"]["output"], "original\n",
        "{original}"
    );
    git(&repo, &["replace", "original", "HEAD"]);
    let replaced = client.call("repo_show", args.clone());
    assert_eq!(
        replaced["structuredContent"]["output"], "replacement\n",
        "{replaced}"
    );
    git(&repo, &["replace", "-d", "original"]);
    let restored = client.call("repo_show", args);
    assert_eq!(
        restored["structuredContent"]["output"], "original\n",
        "{restored}"
    );
}

#[test]
fn default_history_ranges_stop_at_the_limit_or_eof() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path();
    git(repo, &["init"]);
    fs::write(repo.join("short"), "first\nsecond\n").unwrap();
    fs::write(repo.join("long"), "line\n".repeat(1001)).unwrap();
    git(repo, &["add", "short", "long"]);
    git(repo, &["commit", "-m", "fixture"]);
    let mut client = Client::new(repo);
    let show = client.call(
        "repo_show",
        json!({"directory":repo,"ref":"HEAD","path":"long"}),
    );
    let result = &show["structuredContent"];
    assert_eq!(
        result["output"].as_str().unwrap().lines().count(),
        1000,
        "{show}"
    );
    assert_eq!(result["has_more_lines"], true);
    let blame = client.call("repo_blame", json!({"directory":repo,"path":"short"}));
    assert_eq!(
        blame["structuredContent"]["output"]
            .as_str()
            .unwrap()
            .lines()
            .count(),
        2,
        "{blame}"
    );
}

#[test]
fn worktrees_do_not_reveal_outside_paths() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let repo = root.join("repo");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init"]);
    fs::write(repo.join("file"), "content\n").unwrap();
    git(&repo, &["add", "file"]);
    git(&repo, &["commit", "-m", "fixture"]);
    git(&repo, &["worktree", "add", "--detach", "../outside"]);
    let mut client = Client::new(&repo);
    let result = client.call("repo_worktrees", json!({"directory":repo,"summary":true}));
    assert_ne!(result["isError"], true, "{result}");
    let output = result["structuredContent"].to_string();
    assert!(output.contains(repo.to_str().unwrap()), "{result}");
    assert!(
        result["structuredContent"]["worktrees"][0]["head"].is_string(),
        "{result}"
    );
    assert!(
        result["structuredContent"]["worktrees"][0]["status"].is_object(),
        "{result}"
    );
    assert!(!output.contains("outside"), "{result}");
}
