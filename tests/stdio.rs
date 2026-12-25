use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, Command, Stdio},
};

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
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
    assert!(out.status.success(), "{:?}", out);
}

struct Client(Child);
impl Drop for Client {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        let _ = self.0.wait();
    }
}

impl Client {
    fn new(root: &Path) -> Self {
        Self::start(root, false)
    }
    fn start(root: &Path, write: bool) -> Self {
        Self::scoped(root, write, None)
    }
    fn scoped(root: &Path, write: bool, scope: Option<&Path>) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_git-mcp"));
        if let Some(scope) = scope {
            command.arg("--allow-write").arg(scope);
        }
        if write {
            let path = std::env::var_os("PATH").unwrap();
            let paths = std::iter::once(root.join("bin")).chain(std::env::split_paths(&path));
            command
                .arg("--allow-write")
                .env("HOME", root)
                .env("XDG_CONFIG_HOME", root)
                .env("PATH", std::env::join_paths(paths).unwrap());
        }
        Self::spawn(root, command)
    }
    fn spawn(root: &Path, mut command: Command) -> Self {
        let mut c = Self(
            command
                .arg("--root")
                .arg(root)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let init = c.request("initialize",json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}));
        let icon = &init["result"]["serverInfo"]["icons"][0];
        assert_eq!(icon["mimeType"], "image/svg+xml");
        assert!(
            icon["src"]
                .as_str()
                .unwrap()
                .starts_with("data:image/svg+xml;base64,")
        );
        writeln!(
            c.0.stdin.as_mut().unwrap(),
            "{}",
            json!({"jsonrpc":"2.0","method":"notifications/initialized"})
        )
        .unwrap();
        c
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
        self.request("tools/call", json!({"name":name,"arguments":args}))
    }
    fn ok(&mut self, name: &str, args: Value) -> Value {
        let r = self.call(name, args);
        assert!(r["result"]["structuredContent"].is_object(), "{r}");
        r["result"]["structuredContent"].clone()
    }
    fn reject(&mut self, name: &str, args: Value) {
        let r = self.call(name, args);
        if r["result"]["isError"] == true {
            assert!(r["result"]["structuredContent"]["error"]["code"].is_string());
        }
        assert!(
            r["error"].is_object() || r["result"]["isError"] == true,
            "{r}"
        );
    }
}

#[test]
fn pre_push_checks_linked_worktree_without_external_commands() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    git(dir, &["init", "-b", "main"]);
    git(dir, &["commit", "--allow-empty", "-m", "base"]);
    git(dir, &["update-ref", "refs/remotes/origin/topic", "HEAD"]);
    let linked = dir.join("linked");
    git(dir, &["worktree", "add", "-b", "topic", "linked"]);
    let key = dir.join("signer");
    assert!(
        Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-f"])
            .arg(&key)
            .status()
            .unwrap()
            .success()
    );
    git(dir, &["config", "gpg.format", "ssh"]);
    git(dir, &["config", "user.signingkey", key.to_str().unwrap()]);
    fs::create_dir(linked.join("dir")).unwrap();
    fs::write(linked.join("dir/a"), "committed").unwrap();
    git(&linked, &["add", "dir/a"]);
    git(&linked, &["commit", "-S", "-m", "signed"]);

    let mut command = Command::new(env!("CARGO_BIN_EXE_git-mcp"));
    command
        .env("PATH", "")
        .arg("--pre-push-signer")
        .arg(key.with_extension("pub"));
    let mut client = Client::spawn(dir, command);
    let args = json!({"directory":linked});
    let checked = client.ok("git_pre_push_check", args.clone());
    assert_eq!(checked["ok"], true, "{checked}");
    assert_eq!(checked["branch"], "topic");
    assert_eq!(checked["base_source"], "local_tracking_ref");
    assert_eq!(
        checked["commits"],
        json!([{"commit":checked["head"],"signature":"valid_trusted"}])
    );
    let digest = checked["tree_sha256"].as_str().unwrap();
    assert_eq!(digest.len(), 64);

    let mut unconfigured = Client::new(dir);
    let untrusted = unconfigured.ok("git_pre_push_check", args.clone());
    assert_eq!(untrusted["ok"], false);
    assert_eq!(untrusted["commits"][0]["signature"], "untrusted");

    fs::write(linked.join("dir/a"), "staged").unwrap();
    git(&linked, &["add", "dir/a"]);
    fs::write(linked.join("dir/a"), "dirty").unwrap();
    let gitdir = dir.join(".git/worktrees/linked");
    let index = fs::read(gitdir.join("index")).unwrap();
    assert_eq!(client.ok("git_pre_push_check", args.clone()), checked);
    assert_eq!(fs::read(gitdir.join("index")).unwrap(), index);
    git(&linked, &["commit", "--no-gpg-sign", "-m", "unsigned"]);
    let rejected = client.ok("git_pre_push_check", args);
    assert_eq!(rejected["ok"], false);
    assert_ne!(rejected["tree_sha256"], checked["tree_sha256"]);
    assert_eq!(rejected["commits"][0]["signature"], "unsigned");
    assert_eq!(rejected["commits"][1]["signature"], "valid_trusted");
}

#[test]
fn pre_push_requires_a_known_base_and_scoped_checkout() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    git(dir, &["init", "-b", "main"]);
    git(dir, &["commit", "--allow-empty", "-m", "base"]);
    let mut client = Client::new(dir);
    client.reject("git_pre_push_check", json!({"directory":dir}));
    client.reject(
        "git_pre_push_check",
        json!({"directory":dir,"base_commit":"HEAD"}),
    );
    client.reject(
        "git_pre_push_check",
        json!({"directory":dir.parent().unwrap()}),
    );
    let state = client.ok("repo_inspect", json!({"directory":dir}));
    let checked = client.ok(
        "git_pre_push_check",
        json!({"directory":dir,"base_commit":state["head"]}),
    );
    assert_eq!(checked["base_source"], "explicit_commit");
    assert_eq!(checked["ok"], true);
    assert_eq!(checked["commits"], json!([]));
}

#[test]
fn inspect_and_compare() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    git(dir, &["init", "-b", "main"]);
    let mut c = Client::new(dir);
    let list = c.request("tools/list", json!({}));
    let tools = list["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 5);
    let schema = &tools.iter().find(|t| t["name"] == "repo_diff").unwrap()["inputSchema"];
    assert_eq!(schema["if"]["properties"]["mode"]["const"], "base");
    assert_eq!(schema["then"]["required"], json!(["base"]));
    assert_eq!(schema["else"]["properties"]["base"]["type"], "null");
    let plan = c.ok("repo_root_plan", json!({"directory":dir.parent().unwrap()}));
    assert_eq!(plan["status"], "approval_required");
    c.reject("repo_inspect", json!({"directory":dir.parent().unwrap()}));
    c.reject("repo_root_plan", json!({"directory":"../"}));
    assert!(
        tools
            .iter()
            .all(|t| t["annotations"]["readOnlyHint"] == true)
    );
    let args = json!({"directory":dir});
    c.reject("git_stage", json!({"directory":dir,"paths":["a"]}));
    let empty = c.ok("repo_inspect", args.clone());
    assert_eq!(empty["branch"], "main");
    assert_eq!(empty["detached"], false);
    assert!(empty["head"].is_null());
    let file = dir.join("a");
    fs::write(&file, "first\n").unwrap();
    git(dir, &["add", "a"]);
    git(dir, &["commit", "-m", "fixture"]);
    fs::write(&file, "second\n").unwrap();
    git(dir, &["add", "a"]);
    fs::write(&file, "third\n").unwrap();
    fs::write(dir.join("other"), "private").unwrap();
    let index = fs::read(dir.join(".git/index")).unwrap();
    let state = c.ok(
        "repo_inspect",
        json!({"directory":dir,"summary":true,"base":"HEAD"}),
    );
    assert_eq!(
        state["status"],
        json!({"changed":2,"staged":1,"unstaged":1,"untracked":1,"conflicts":0})
    );
    assert_eq!(state["head"], state["base"]);
    assert!(state["staged_stat"].as_str().unwrap().contains("1 file"));
    assert!(
        c.ok("repo_diff", args)["output"]
            .as_str()
            .unwrap()
            .contains("1 file")
    );
    for (mode, base, from, to) in [
        ("staged", None, "first", "second"),
        ("unstaged", None, "second", "third"),
        ("base", Some("main"), "first", "third"),
    ] {
        let r = c.ok(
            "repo_diff",
            json!({"directory":dir,"mode":mode,"base":base,"format":"patch","paths":["a"]}),
        );
        let patch = r["output"].as_str().unwrap();
        assert!(patch.contains(&format!("-{from}\n+{to}")));
        assert_eq!(r["truncated"], false);
    }
    assert_eq!(
        c.ok("repo_diff", json!({"directory":dir,"paths":["*"]}))["bytes"],
        0
    );
    let cut = c.ok("repo_diff", json!({"directory":dir,"max_bytes":3}));
    assert_eq!(cut["bytes"], 3);
    assert_eq!(cut["truncated"], true);
    assert_eq!(fs::read(dir.join(".git/index")).unwrap(), index);
}

#[test]
fn comparison_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let mut c = Client::new(tmp.path());
    for (mode, base, hint) in [
        ("base", None, "requires"),
        ("base", Some(""), "requires"),
        ("staged", Some("HEAD"), "remove base"),
        ("unstaged", Some("HEAD"), "remove base"),
    ] {
        let reply = c.call(
            "repo_diff",
            json!({"directory":tmp.path(),"mode":mode,"base":base}),
        );
        assert_eq!(reply["result"]["isError"], true, "{reply}");
        let error = &reply["result"]["structuredContent"]["error"];
        assert_eq!(error["code"], "invalid_params");
        let message = error["message"].as_str().unwrap();
        assert!(
            !message.contains("invalid_params") && message.contains(hint),
            "{message}"
        );
    }
}

#[test]
fn boundaries() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    git(dir, &["init"]);
    let mut c = Client::new(dir);
    for bad in [
        json!({"paths":["../a"]}),
        json!({"paths":["/a"]}),
        json!({"max_bytes":0}),
        json!({"max_bytes":65537}),
        json!({"mode":"base"}),
        json!({"base":"HEAD"}),
        json!({"mode":"base","base":"--help"}),
        json!({"mode":"base","base":"missing"}),
        json!({"command":"push"}),
    ] {
        let mut args = bad;
        args["directory"] = json!(dir);
        c.reject("repo_diff", args);
    }
    for (path, code) in [
        (Path::new("."), "invalid_params"),
        (dir.parent().unwrap(), "root_not_allowed"),
        (&dir.join(".git"), "invalid_checkout"),
    ] {
        let reply = c.call("repo_inspect", json!({"directory":path}));
        let error = &reply["result"]["structuredContent"]["error"];
        assert_eq!(error["code"], code);
        assert!(!error["message"].as_str().unwrap().contains(code));
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(dir.parent().unwrap(), dir.join("escape")).unwrap();
        c.reject("repo_inspect", json!({"directory":dir.join("escape")}));
    }
}

#[test]
fn check_changes() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    git(dir, &["init"]);
    let file = dir.join("a:b");
    fs::write(&file, "private text  \n").unwrap();
    git(dir, &["add", "a:b"]);
    let index = fs::read(dir.join(".git/index")).unwrap();
    let mut c = Client::new(dir);
    let check = "git_diff_check";
    assert_eq!(c.ok(check, json!({"directory":dir}))["clean"], true);
    fs::write(&file, "<<<<<<< ours\nmore  \n").unwrap();
    let staged = c.ok(check, json!({"directory":dir,"mode":"staged"}));
    assert_eq!(staged["clean"], false);
    assert_eq!(staged["diagnostics"][0]["path"], "a:b");
    assert_eq!(staged["diagnostics"][0]["line"], 1);
    assert!(!staged.to_string().contains("private text"));
    let result = c.ok(check, json!({"directory":dir,"paths":["a:b"]}));
    assert_eq!(
        result["diagnostics"][0]["message"],
        "leftover conflict marker"
    );
    assert_eq!(result["diagnostics"][1]["line"], 2);
    assert_eq!(fs::read(dir.join(".git/index")).unwrap(), index);
    fs::write(&file, "text\n\n").unwrap();
    fs::write(dir.join("b"), "second  \n").unwrap();
    git(dir, &["add", "a:b", "b"]);
    let both = c.ok(check, json!({"directory":dir,"mode":"staged"}));
    assert_eq!(both["diagnostics"][1]["path"], "b");
    let index = fs::read(dir.join(".git/index")).unwrap();
    fs::write(&file, "bad  \n").unwrap();
    let cut = c.ok(check, json!({"directory":dir,"max_bytes":1}));
    assert_eq!(cut["truncated"], true);
    assert_eq!(cut["clean"], false);
    assert_eq!(cut["diagnostics"], json!([]));
    c.reject(check, json!({"directory":dir,"mode":"base"}));
    c.reject(check, json!({"directory":dir,"paths":["../a"]}));
    c.reject(check, json!({"directory":dir,"max_bytes":0}));
    c.reject(check, json!({"directory":dir,"args":["--exit-code"]}));
    assert_eq!(fs::read(dir.join(".git/index")).unwrap(), index);
}

#[test]
fn worktree_scope() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    git(dir, &["init"]);
    git(dir, &["commit", "--allow-empty", "-m", "fixture"]);
    let scope = dir.join("trees");
    fs::create_dir(&scope).unwrap();
    let other = dir.join("other");
    fs::create_dir(&other).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_git-mcp"));
    let mut c = Client(
        command
            .arg("--root")
            .arg(dir)
            .arg("--allow-write")
            .arg(&scope)
            .arg("--allow-write")
            .arg(&other)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    c.request("initialize",json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}));
    writeln!(
        c.0.stdin.as_mut().unwrap(),
        "{}",
        json!({"jsonrpc":"2.0","method":"notifications/initialized"})
    )
    .unwrap();
    for name in ["trees/group/one", "trees/two", "other/three", "trees-other"] {
        git(dir, &["worktree", "add", "--detach", name]);
        let path = dir.join(name);
        fs::write(path.join("a"), "change").unwrap();
        let args = json!({"directory":path,"paths":["a"]});
        if name == "trees-other" {
            c.reject("git_stage", args);
            assert_eq!(
                c.ok("repo_inspect", json!({"directory":path}))["status"]["untracked"],
                1
            );
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(&path, scope.join("escape")).unwrap();
                c.reject(
                    "git_stage",
                    json!({"directory":scope.join("escape"),"paths":["a"]}),
                );
            }
        } else {
            assert_eq!(c.ok("git_stage", args)["ok"], true);
        }
    }
    let mut root_scope = Client::scoped(dir, false, Some(dir));
    let sibling = dir.join("trees-other");
    assert_eq!(
        root_scope.ok("git_stage", json!({"directory":sibling,"paths":["a"]}))["ok"],
        true
    );
    for invalid in [dir.parent().unwrap(), Path::new(".")] {
        let out = Command::new(env!("CARGO_BIN_EXE_git-mcp"))
            .arg("--root")
            .arg(dir)
            .arg("--allow-write")
            .arg(invalid)
            .output()
            .unwrap();
        assert!(!out.status.success());
    }
}

#[test]
fn delivery_scope() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    git(dir, &["init", "-b", "main"]);
    let mut c = Client::start(dir, true);
    let list = c.request("tools/list", json!({}));
    assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 11);
    for paths in [json!([]), json!([".."]), json!(["."]), json!(["/a"])] {
        c.reject("git_stage", json!({"directory":dir,"paths":paths}));
    }
    c.reject(
        "git_stage",
        json!({"directory":dir,"paths":["a"],"force":true}),
    );
    c.reject("git_commit", json!({"directory":dir,"message":"  "}));
    c.reject(
        "git_verify_commit",
        json!({"directory":dir,"commit":"--help"}),
    );
    c.reject(
        "git_remote_info",
        json!({"directory":dir,"repository":"../a"}),
    );
    c.reject(
        "git_remote_info",
        json!({"directory":dir,"repository":"a/b"}),
    );
    fs::write(dir.join("-a"), "before").unwrap();
    let args = json!({"directory":dir,"paths":["-a"]});
    assert_eq!(c.ok("git_stage", args.clone())["ok"], true);
    assert_eq!(c.ok("git_unstage", args.clone())["ok"], true);
    assert_eq!(
        c.ok("repo_inspect", json!({"directory":dir}))["status"]["untracked"],
        1
    );
    git(dir, &["add", "--", "-a"]);
    git(dir, &["commit", "-m", "fixture"]);
    fs::write(dir.join("-a"), "after").unwrap();
    assert_eq!(c.ok("git_stage", args.clone())["ok"], true);
    assert_eq!(c.ok("git_unstage", args)["ok"], true);
    assert_eq!(fs::read_to_string(dir.join("-a")).unwrap(), "after");
    git(dir, &["worktree", "add", "--detach", "linked"]);
    let linked = dir.join("linked");
    let linked_args = json!({"directory":linked,"paths":["-a"]});
    c.reject("git_stage", linked_args.clone());
    let mut other = Client::start(&linked, true);
    assert_eq!(other.ok("git_stage", linked_args)["ok"], true);
}

#[cfg(unix)]
#[test]
fn signed_delivery() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    git(dir, &["init", "-b", "main"]);
    git(dir, &["init", "--bare", "remote.git"]);
    git(
        dir,
        &["remote", "add", "origin", "git@github.com:owner/demo.git"],
    );
    fs::create_dir(dir.join("bin")).unwrap();
    let ssh = dir.join("bin/ssh");
    fs::write(&ssh,r#"#!/bin/sh
case "$*" in
  *git-receive-pack*) exec git-receive-pack remote.git ;;
  *) echo "Hi owner! You've successfully authenticated, but GitHub does not provide shell access." >&2; exit 1 ;;
esac
"#).unwrap();
    fs::set_permissions(&ssh, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        Command::new("ssh-keygen")
            .current_dir(dir)
            .args(["-q", "-t", "ed25519", "-N", "", "-f", "key"])
            .status()
            .unwrap()
            .success()
    );
    let public = fs::read_to_string(dir.join("key.pub")).unwrap();
    fs::write(
        dir.join("allowed"),
        format!("test@example.invalid {public}"),
    )
    .unwrap();
    for (key, value) in [
        ("user.name", "Test"),
        ("user.email", "test@example.invalid"),
        ("gpg.format", "ssh"),
        ("user.signingkey", dir.join("key").to_str().unwrap()),
        (
            "gpg.ssh.allowedSignersFile",
            dir.join("allowed").to_str().unwrap(),
        ),
    ] {
        git(dir, &["config", key, value]);
    }
    let mut c = Client::start(dir, true);
    fs::write(dir.join("a"), "content").unwrap();
    let stage = json!({"directory":dir,"paths":["a"]});
    assert_eq!(c.ok("git_stage", stage)["ok"], true);
    let result = c.ok(
        "git_commit",
        json!({"directory":dir,"message":"test: sign fixture"}),
    );
    assert_eq!(result["verified"], true, "{result}");
    let oid = &result["commit"];
    assert_eq!(
        c.ok("git_verify_commit", json!({"directory":dir,"commit":oid}))["verified"],
        true
    );
    let remote = json!({"directory":dir,"repository":"owner/demo"});
    assert_eq!(c.ok("git_remote_info", remote.clone())["login"], "owner");
    let push = json!({"directory":dir,"commit":oid,"branch":"main","repository":"owner/demo","login":"owner"});
    for (key, value) in [
        ("login", "other"),
        ("branch", "other"),
        ("repository", "other/demo"),
        ("commit", "stale"),
        ("force", "true"),
    ] {
        let mut bad = push.clone();
        bad[key] = json!(value);
        c.reject("git_push", bad);
    }
    assert_eq!(c.ok("git_push", push)["commit"], *oid);
    assert_eq!(
        fs::read_to_string(dir.join("remote.git/refs/heads/main"))
            .unwrap()
            .trim(),
        oid.as_str().unwrap()
    );
    git(
        dir,
        &[
            "remote",
            "set-url",
            "--add",
            "--push",
            "origin",
            "git@github.com:owner/demo.git",
        ],
    );
    git(
        dir,
        &[
            "remote",
            "set-url",
            "--add",
            "--push",
            "origin",
            "git@github.com:other/demo.git",
        ],
    );
    c.reject("git_remote_info", remote);
}

#[test]
fn linked_worktree() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    git(dir, &["init"]);
    git(dir, &["commit", "--allow-empty", "-m", "fixture"]);
    git(dir, &["worktree", "add", "--detach", "linked"]);
    let linked = dir.join("linked");
    let mut c = Client::new(&linked);
    let check = "git_diff_check";
    assert_eq!(c.ok(check, json!({"directory":linked}))["clean"], true);
    c.reject(check, json!({"directory":dir}));
    let state = c.ok("repo_inspect", json!({"directory":linked}));
    assert!(state["branch"].is_null());
    assert_eq!(state["detached"], true);
    assert!(state["head"].is_string());
    c.reject("repo_inspect", json!({"directory":dir}));
}
