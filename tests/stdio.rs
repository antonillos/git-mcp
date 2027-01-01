use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, Command, Stdio},
};

mod common;
use common::fixture_path;

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(dir)
        .env_clear()
        .env("PATH", fixture_path())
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
        command.env("PATH", fixture_path());
        if let Some(scope) = scope {
            command.arg("--allow-write").arg(scope);
        }
        if write {
            let path = fixture_path();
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
        let server = &init["result"]["serverInfo"];
        assert_eq!(server["name"], env!("CARGO_PKG_NAME"));
        assert_eq!(server["version"], env!("CARGO_PKG_VERSION"));
        let icon = &server["icons"][0];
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
    git(
        &linked,
        &["update-ref", "refs/remotes/origin/review/topic", "HEAD"],
    );
    let mut targeted = args.clone();
    targeted["target_branch"] = json!("review/topic");
    client.reject("git_pre_push_check", targeted.clone());
    targeted["base_commit"] = checked["base_commit"].clone();
    let review = client.ok("git_pre_push_check", targeted.clone());
    assert_eq!(review["branch"], "topic");
    assert_eq!(review["target_branch"], "review/topic");
    assert_eq!(review["base_source"], "explicit_target_tip");
    assert_eq!(review["base_commit"], checked["base_commit"]);
    assert_eq!(review["head"], checked["head"]);
    assert_eq!(review["commits"], checked["commits"]);
    assert_eq!(review["tree_sha256"], checked["tree_sha256"]);
    for invalid in ["", "-option", "HEAD", "@{-1}", "topic:*"] {
        targeted["target_branch"] = json!(invalid);
        client.reject("git_pre_push_check", targeted.clone());
    }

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

    git(&linked, &["restore", "--", "dir/a"]);
    git(
        &linked,
        &["checkout", "--detach", checked["head"].as_str().unwrap()],
    );
    let mut detached = json!({"directory":linked,"target_branch":"review/topic","base_commit":checked["base_commit"]});
    client.reject("git_pre_push_check", detached.clone());
    detached["commit"] = checked["head"].clone();
    let detached_check = client.ok("git_pre_push_check", detached.clone());
    assert_eq!(detached_check["branch"], Value::Null);
    assert_eq!(detached_check["ok"], true);
    assert_eq!(detached_check["commits"], checked["commits"]);
    detached["base_commit"] = rejected["head"].clone();
    client.reject("git_pre_push_check", detached);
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
    assert_eq!(tools.len(), 14);
    let untracked = tools
        .iter()
        .find(|t| t["name"] == "repo_untracked")
        .unwrap();
    assert_eq!(untracked["annotations"]["readOnlyHint"], true);
    for name in ["git_ls_remote", "git_worktree_add"] {
        assert!(!tools.iter().any(|tool| tool["name"] == name));
    }
    let schema = &tools.iter().find(|t| t["name"] == "repo_diff").unwrap()["inputSchema"];
    assert_eq!(schema["if"]["properties"]["mode"]["const"], "base");
    assert_eq!(schema["then"]["required"], json!(["base"]));
    assert_eq!(schema["else"]["properties"]["base"]["type"], "null");
    assert_eq!(schema["properties"]["max_bytes"]["maximum"], 65536);
    assert_eq!(schema["properties"]["max_bytes"]["minimum"], 1);
    assert_eq!(
        schema["allOf"][0]["then"]["properties"]["format"]["enum"],
        json!(["patch", "manifest"])
    );
    assert_eq!(
        schema["allOf"][1]["then"]["properties"]["paths"]["type"],
        "null"
    );
    assert!(
        tools.iter().find(|t| t["name"] == "repo_diff").unwrap()["description"]
            .as_str()
            .unwrap()
            .contains("untracked")
    );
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
fn patch_pagination_and_limit_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    git(dir, &["init"]);
    let content = "abcé\n".repeat(15000);
    fs::write(dir.join("large"), &content).unwrap();
    git(dir, &["add", "large"]);
    let index = fs::read(dir.join(".git/index")).unwrap();
    let mut c = Client::new(dir);
    for limit in [0, 65537] {
        let reply = c.call("repo_diff", json!({"directory":dir,"max_bytes":limit}));
        let message = reply["result"]["structuredContent"]["error"]["message"]
            .as_str()
            .unwrap();
        assert!(message.contains("65536") && message.contains("paths"));
    }
    let mut offset = 0;
    let mut patch = String::new();
    let mut pages = 0;
    loop {
        let result = c.ok("repo_diff", json!({"directory":dir,"mode":"staged","format":"patch","max_bytes":4095,"offset_bytes":offset}));
        let part = result["output"].as_str().unwrap();
        assert!(part.len() <= 4095);
        patch.push_str(part);
        pages += 1;
        if result["truncated"] == false {
            assert!(result["next_offset"].is_null());
            break;
        }
        let next = result["next_offset"].as_u64().unwrap() as usize;
        assert_eq!(next, offset + result["bytes"].as_u64().unwrap() as usize);
        offset = next;
        assert!(pages < 100);
    }
    assert!(pages > 1);
    assert!(patch.contains(&format!("+{}", content.replace('\n', "\n+"))[..100]));
    assert_eq!(patch.matches("+abcé\n").count(), 15000);
    assert_eq!(fs::read(dir.join(".git/index")).unwrap(), index);
}

#[test]
fn strict_patch_pages_preserve_utf8_and_reject_invalid_bytes() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    git(dir, &["init"]);
    fs::write(dir.join("text"), "prefixéend\n").unwrap();
    git(dir, &["add", "text"]);
    let mut c = Client::new(dir);
    let args = json!({"directory":dir,"mode":"staged","format":"patch"});
    let full = c.ok("repo_diff", args.clone())["output"]
        .as_str()
        .unwrap()
        .to_owned();
    let split = full.find("é").unwrap() + 1;
    let mut page_args = args.clone();
    page_args["max_bytes"] = json!(split);
    page_args["offset_bytes"] = json!(0);
    let first = c.ok("repo_diff", page_args.clone());
    assert_eq!(first["output"].as_str().unwrap(), &full[..split - 1]);
    page_args["offset_bytes"] = first["next_offset"].clone();
    let second = c.ok("repo_diff", page_args.clone());
    assert_eq!(
        format!(
            "{}{}",
            first["output"].as_str().unwrap(),
            second["output"].as_str().unwrap()
        ),
        full
    );
    for limit in 1..=3 {
        page_args["max_bytes"] = json!(limit);
        page_args["offset_bytes"] = json!(full.find("é").unwrap());
        let response = c.call("repo_diff", page_args.clone());
        if response["result"]["isError"] == true {
            assert!(response.to_string().contains("max_bytes is too small"));
        } else {
            assert!(
                response["result"]["structuredContent"]["output"]
                    .as_str()
                    .is_some()
            );
        }
    }
    fs::write(dir.join("text"), b"invalid \xff and \xc3\xa9\n").unwrap();
    git(dir, &["add", "text"]);
    let response = c.call(
        "repo_diff",
        json!({"directory":dir,"mode":"staged","format":"patch","offset_bytes":0}),
    );
    assert_eq!(response["result"]["isError"], true, "{response}");
    assert!(
        response
            .to_string()
            .contains("Diff contains non-UTF-8 bytes; narrow paths")
    );
}

#[test]
fn directory_scope_truncation_preserves_index() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    git(dir, &["init"]);
    fs::create_dir(dir.join("many")).unwrap();
    for i in 0..1500 {
        fs::write(
            dir.join(format!("many/{i:04}-{}", "x".repeat(45))),
            "before",
        )
        .unwrap();
    }
    git(dir, &["add", "."]);
    git(dir, &["commit", "-m", "fixture"]);
    for i in 0..1500 {
        fs::write(dir.join(format!("many/{i:04}-{}", "x".repeat(45))), "after").unwrap();
    }
    let index = fs::read(dir.join(".git/index")).unwrap();
    let mut c = Client::start(dir, true);
    let result = c.call(
        "git_stage",
        json!({"directory":dir,"directory_scope":["many"]}),
    );
    assert_eq!(result["result"]["isError"], true, "{result}");
    assert!(
        result
            .to_string()
            .contains("Modified file list exceeds the staging limit")
    );
    assert_eq!(index, fs::read(dir.join(".git/index")).unwrap());
}

#[test]
fn delivery_scope_explains_read_and_write_difference() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    git(root, &["init"]);
    git(root, &["commit", "--allow-empty", "-m", "fixture"]);
    git(root, &["worktree", "add", "--detach", "linked"]);
    let linked = root.join("linked");
    let mut client = Client::start(root, true);
    assert!(client.ok("repo_inspect", json!({"directory":linked}))["head"].is_string());
    let reply = client.call(
        "git_remote_info",
        json!({"directory":linked,"repository":"owner/repo"}),
    );
    let error = &reply["result"]["structuredContent"]["error"];
    assert_eq!(error["code"], "root_not_allowed");
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("exact write root")
    );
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
    command.env("PATH", fixture_path());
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
    let tools = list["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 22);
    for name in ["git_ls_remote", "git_worktree_add"] {
        assert!(tools.iter().any(|tool| tool["name"] == name));
    }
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

#[test]
fn scoped_worktree_add() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let dir = root.join("source");
    fs::create_dir(&dir).unwrap();
    git(&dir, &["init", "-b", "main"]);
    git(&dir, &["commit", "--allow-empty", "-m", "base"]);
    let mut reader = Client::new(&root);
    let oid = reader.ok("repo_inspect", json!({"directory":dir}))["head"].clone();
    let target = root.join("review");
    let args = json!({"directory":dir,"path":target,"commit":oid});
    reader.reject("git_worktree_add", args.clone());
    reader.reject("git_ls_remote", json!({"directory":dir}));
    Client::start(&dir, true).reject("git_worktree_add", args.clone());
    Client::scoped(&root, false, Some(&dir)).reject("git_worktree_add", args.clone());
    let mut c = Client::scoped(&root, true, Some(&root));
    for path in [
        dir.clone(),
        dir.join(".git/bad"),
        root.join("missing/new"),
        "relative".into(),
    ] {
        c.reject(
            "git_worktree_add",
            json!({"directory":dir,"path":path,"commit":oid}),
        );
    }
    for (key, value) in [
        ("commit", "HEAD"),
        ("new_branch", "-bad"),
        ("new_branch", "bad..ref"),
        ("force", "yes"),
    ] {
        let mut bad = args.clone();
        bad[key] = json!(value);
        c.reject("git_worktree_add", bad);
    }
    assert!(!target.exists());
    let index = fs::read(dir.join(".git/index")).unwrap();
    assert_eq!(c.ok("git_worktree_add", args.clone())["detached"], true);
    let state = reader.ok("repo_inspect", json!({"directory":target}));
    assert_eq!(state["head"], oid);
    assert_eq!(state["detached"], true);
    c.reject("git_worktree_add", args);
    let branch = root.join("feature");
    c.ok(
        "git_worktree_add",
        json!({"directory":dir,"path":branch,"commit":oid,"new_branch":"topic/test"}),
    );
    assert_eq!(
        reader.ok("repo_inspect", json!({"directory":branch}))["branch"],
        "topic/test"
    );
    assert_eq!(index, fs::read(dir.join(".git/index")).unwrap());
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
    // Control ssh -G and transport independently of any machine SSH configuration.
    fs::write(&ssh,r#"#!/bin/sh
case "$*" in
  *-G*broken-alias*) echo private-diagnostic >&2; exit 1 ;;
  *-T*long-banner-alias*)
    printf '%s\n' "Hi owner! You've successfully authenticated, but GitHub does not provide shell access." >&2
    printf 'SECRET_CONSUMED_PAYLOAD' >&2
    i=0
    while [ "$i" -lt 100 ]; do printf '                      '; i=$((i + 1)); done >&2
    printf 'SECRET_TRAILING_PAYLOAD' >&2
    exit 1 ;;
  *-T*banner-alias*) echo secret-shell-banner >&2; exit 1 ;;
  *ProxyCommand*) touch evil-side-effect; exit 1 ;;
  *-G*other-alias*) echo 'hostname non-github.example' ;;
  *-G*) echo 'hostname github.com' ;;
  *git-receive-pack*)
    echo attempt >> .git/push-attempts
    if [ -f .git/delete-detached-target ]; then
      git --git-dir=remote.git update-ref -d refs/heads/detached/topic || exit 1
    fi
    exec git-receive-pack remote.git ;;
  *git-upload-pack*) if [ -f .git/block-verification ]; then exit 1; fi; exec git-upload-pack remote.git ;;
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
    let snapshot = c.ok("repo_snapshot", json!({"directory":dir,"token_only":true}));
    let commit = json!({"directory":dir,"message":"test: sign fixture","expected_snapshot":snapshot["snapshot"]});
    fs::write(dir.join("a"), "changed").unwrap();
    c.reject("git_commit", commit.clone());
    fs::write(dir.join("a"), "content").unwrap();
    let result = c.ok("git_commit", commit);
    assert_eq!(result["verified"], true, "{result}");
    let oid = &result["commit"];
    assert_eq!(
        c.ok("git_verify_commit", json!({"directory":dir,"commit":oid}))["verified"],
        true
    );
    let remote = json!({"directory":dir,"repository":"owner/demo"});
    assert_eq!(c.ok("git_remote_info", remote.clone())["login"], "owner");
    git(
        dir,
        &[
            "remote",
            "set-url",
            "origin",
            "git@long-banner-alias:owner/demo.git",
        ],
    );
    let oversized = c.call("git_remote_info", remote.clone());
    let error = &oversized["result"]["structuredContent"]["error"];
    assert_eq!(error["code"], "git_error", "{oversized}");
    assert_eq!(
        error["message"],
        "Delivery operation failed. Inspect local and remote state before retrying."
    );
    let serialized = oversized.to_string();
    assert!(!serialized.contains("SECRET_CONSUMED_PAYLOAD"));
    assert!(!serialized.contains("SECRET_TRAILING_PAYLOAD"));
    for (url, code, diagnostic) in [
        (
            "https://private.example/owner/demo.git",
            "invalid_params",
            "unrecognized",
        ),
        (
            "git@other-alias:owner/demo.git",
            "invalid_params",
            "non-GitHub",
        ),
        (
            "git@broken-alias:owner/demo.git",
            "internal_error",
            "ssh -G",
        ),
    ] {
        git(dir, &["remote", "set-url", "origin", url]);
        let result = c.call("git_remote_info", remote.clone());
        let error = &result["result"]["structuredContent"]["error"];
        assert_eq!(error["code"], code, "{result}");
        assert!(error["message"].as_str().unwrap().contains(diagnostic));
        assert!(!result.to_string().contains(url));
        assert!(!result.to_string().contains("private-diagnostic"));
    }
    let push = json!({"directory":dir,"commit":oid,"branch":"main","repository":"owner/demo","login":"owner"});
    git(
        dir,
        &[
            "remote",
            "set-url",
            "origin",
            "git@banner-alias:owner/demo.git",
        ],
    );
    for (tool, args) in [
        ("git_remote_info", remote.clone()),
        ("git_push", push.clone()),
    ] {
        let result = c.call(tool, args);
        let error = &result["result"]["structuredContent"]["error"];
        assert_eq!(error["code"], "git_error", "{result}");
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .contains("Delivery operation failed")
        );
        assert!(!result.to_string().contains("secret-shell-banner"));
    }
    git(
        dir,
        &[
            "remote",
            "set-url",
            "origin",
            "git@-oProxyCommand=evil:owner/demo.git",
        ],
    );
    let rejected = c.call("git_remote_info", remote.clone());
    assert_eq!(rejected["result"]["isError"], true, "{rejected}");
    assert!(!dir.join("evil-side-effect").exists());
    git(
        dir,
        &[
            "remote",
            "set-url",
            "origin",
            "ssh://git@work-alias/owner/demo.git",
        ],
    );
    assert_eq!(c.ok("git_remote_info", remote.clone())["login"], "owner");
    git(
        dir,
        &[
            "remote",
            "set-url",
            "origin",
            "git@work-alias:owner/demo.git",
        ],
    );
    for (key, value) in [
        ("login", "other"),
        ("branch", "other"),
        ("repository", "other/demo"),
        ("commit", "stale"),
        ("force", "true"),
    ] {
        let mut bad = push.clone();
        bad[key] = json!(value);
        c.reject("git_push", bad.clone());
        bad["dry_run"] = json!(true);
        c.reject("git_push", bad);
    }
    let mut push = push;
    push["verify_remote"] = json!(true);
    let mut dry = push.clone();
    dry["dry_run"] = json!(true);
    let preview = c.ok("git_push", dry);
    assert!(preview["dry_run"].as_bool().unwrap());
    assert!(!dir.join("remote.git/refs/heads/main").exists());
    let delivered = c.ok("git_push", push.clone());
    assert_eq!(delivered["commit"], *oid);
    assert_eq!(delivered["remote_verified"], true);
    let mut lookup = json!({"directory":dir,"repository":"owner/demo","login":"owner","reference":"refs/heads/main"});
    assert_eq!(c.ok("git_ls_remote", lookup.clone())["oid"], *oid);
    lookup["reference"] = json!("refs/tags/missing");
    assert!(c.ok("git_ls_remote", lookup.clone())["oid"].is_null());
    for invalid in ["refs/heads/*", "--upload-pack", "HEAD"] {
        lookup["reference"] = json!(invalid);
        c.reject("git_ls_remote", lookup.clone());
    }
    assert_eq!(preview["preflight"], delivered["preflight"]);
    fs::write(dir.join(".git/block-verification"), "").unwrap();
    let uncertain = c.call("git_push", push);
    assert_eq!(uncertain["result"]["isError"], true, "{uncertain}");
    let message = uncertain["result"]["structuredContent"]["error"]["message"]
        .as_str()
        .unwrap();
    assert!(message.contains("Push completed"));
    assert_eq!(
        fs::read_to_string(dir.join(".git/push-attempts")).unwrap(),
        "attempt\nattempt\n"
    );
    assert_eq!(
        fs::read_to_string(dir.join("remote.git/refs/heads/main"))
            .unwrap()
            .trim(),
        oid.as_str().unwrap()
    );
    check_targeted_push(dir, &mut c, oid.as_str().unwrap());
    check_detached_push(dir, &mut c, oid.as_str().unwrap());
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

fn check_targeted_push(dir: &Path, client: &mut Client, base: &str) {
    fs::remove_file(dir.join(".git/block-verification")).unwrap();
    git(
        dir,
        &[
            "--git-dir=remote.git",
            "update-ref",
            "refs/heads/review/topic",
            base,
        ],
    );
    git(dir, &["checkout", "-b", "local-review"]);
    git(
        dir,
        &["commit", "-S", "--allow-empty", "-m", "signed review"],
    );
    let state = client.ok("repo_inspect", json!({"directory":dir}));
    let head = state["head"].as_str().unwrap();
    git(
        dir,
        &["update-ref", "refs/remotes/origin/review/topic", head],
    );

    let mut push = json!({
        "directory":dir,"commit":head,"branch":"local-review","target_branch":"review/topic",
        "repository":"owner/demo","login":"owner","dry_run":true,"verify_remote":true
    });
    let preview = client.ok("git_push", push.clone());
    assert_eq!(preview["branch"], "local-review");
    assert_eq!(preview["preflight"]["branch"], "review/topic");
    assert_eq!(preview["preflight"]["expected_remote_oid"], base);
    let attempts = dir.join(".git/push-attempts");
    let previous_attempts = fs::read_to_string(&attempts).unwrap();
    let target_ref = dir.join("remote.git/refs/heads/review/topic");
    assert_eq!(fs::read_to_string(&target_ref).unwrap().trim(), base);
    for invalid in [
        "",
        "-option",
        "HEAD",
        "@{-1}",
        "review/*",
        "review/missing",
        "review//topic",
    ] {
        let mut bad = push.clone();
        bad["target_branch"] = json!(invalid);
        client.reject("git_push", bad);
    }
    assert_eq!(fs::read_to_string(&attempts).unwrap(), previous_attempts);

    push["dry_run"] = json!(false);
    let result = client.ok("git_push", push.clone());
    assert_eq!(result["preflight"], preview["preflight"]);
    assert_eq!(result["remote_verified"], true);
    assert_eq!(fs::read_to_string(&target_ref).unwrap().trim(), head);
    assert_eq!(
        fs::read_to_string(dir.join("remote.git/refs/heads/main"))
            .unwrap()
            .trim(),
        base
    );
    assert!(!dir.join("remote.git/refs/heads/local-review").exists());

    // A stale local tracking ref must not hide a non-fast-forward live target.
    git(dir, &["checkout", "main"]);
    git(
        dir,
        &["update-ref", "refs/remotes/origin/review/topic", base],
    );
    push["branch"] = json!("main");
    push["commit"] = json!(base);
    client.reject("git_push", push.clone());
    push["dry_run"] = json!(true);
    client.reject("git_push", push);
    assert_eq!(fs::read_to_string(&target_ref).unwrap().trim(), head);
    assert_eq!(
        fs::read_to_string(attempts).unwrap(),
        format!("{previous_attempts}attempt\n")
    );
}

fn check_detached_push(dir: &Path, client: &mut Client, base: &str) {
    git(dir, &["checkout", "--detach", base]);
    git(
        dir,
        &["commit", "-S", "--allow-empty", "-m", "signed detached"],
    );
    let state = client.ok("repo_inspect", json!({"directory":dir}));
    let head = state["head"].as_str().unwrap();
    let reference = "refs/heads/detached/topic";
    let target_ref = dir.join("remote.git").join(reference);
    let attempts = dir.join(".git/push-attempts");
    let previous_attempts = fs::read_to_string(&attempts).unwrap();
    let mut push = json!({
        "directory":dir, "commit":head, "repository":"owner/demo", "login":"owner",
        "expected_remote_oid":base, "dry_run":true, "verify_remote":true
    });
    client.reject("git_push", push.clone());
    push["target_branch"] = json!("detached/topic");
    client.reject("git_push", push.clone());
    git(
        dir,
        &["--git-dir=remote.git", "update-ref", reference, base],
    );
    let mut missing_expected = push.clone();
    missing_expected
        .as_object_mut()
        .unwrap()
        .remove("expected_remote_oid");
    client.reject("git_push", missing_expected);
    let preview = client.ok("git_push", push.clone());
    assert_eq!(preview["branch"], Value::Null);
    assert_eq!(preview["preflight"]["expected_remote_oid"], base);
    assert_eq!(fs::read_to_string(&attempts).unwrap(), previous_attempts);
    let mut invalid = push.clone();
    invalid["expected_remote_oid"] = json!(head);
    client.reject("git_push", invalid);
    let mut invalid = push.clone();
    invalid["login"] = json!("other");
    client.reject("git_push", invalid);
    let mut invalid = push.clone();
    invalid["commit"] = json!(base);
    client.reject("git_push", invalid);

    push["dry_run"] = json!(false);
    let trigger = dir.join(".git/delete-detached-target");
    fs::write(&trigger, "").unwrap();
    client.reject("git_push", push.clone());
    assert!(!target_ref.exists());
    fs::remove_file(trigger).unwrap();
    git(
        dir,
        &["--git-dir=remote.git", "update-ref", reference, base],
    );
    let result = client.ok("git_push", push.clone());
    assert_eq!(result["remote_verified"], true);
    assert_eq!(fs::read_to_string(target_ref).unwrap().trim(), head);
    assert_eq!(
        fs::read_to_string(&attempts).unwrap(),
        format!("{previous_attempts}attempt\nattempt\n")
    );
    assert_eq!(
        client.ok("repo_inspect", json!({"directory":dir}))["head"],
        head
    );

    git(dir, &["checkout", "--detach", base]);
    push["commit"] = json!(base);
    push["expected_remote_oid"] = json!(head);
    client.reject("git_push", push);
}

#[test]
fn prepare_delivery_validates_review_and_includes_raw_new_file_evidence() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    git(dir, &["init", "-b", "main"]);
    fs::write(dir.join("tracked"), "committed").unwrap();
    git(dir, &["add", "tracked"]);
    git(dir, &["commit", "-m", "base"]);
    git(dir, &["checkout", "--detach"]);
    fs::write(dir.join("tracked"), "indexed").unwrap();
    git(dir, &["add", "tracked"]);
    fs::write(dir.join("tracked"), "working").unwrap();
    fs::write(dir.join("new"), "new contents").unwrap();
    let mut client = Client::new(dir);
    let identity = client.ok("runtime_identity", json!({}));
    let identity = &identity["runtimeIdentity"];
    assert_eq!(identity["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(identity["capabilitiesVersion"], 1);
    assert_eq!(
        identity["revision"],
        json!(option_env!("GIT_MCP_BUILD_REVISION"))
    );
    assert_eq!(identity["skillsFingerprint"].as_str().unwrap().len(), 64);
    let scoped = client.ok(
        "repo_snapshot",
        json!({"directory":dir,"scope":"all","paths":["new"]}),
    );
    let snapshot = client.ok("repo_snapshot", json!({"directory":dir}));
    let args = json!({
        "directory":dir,"expected_snapshot":snapshot["snapshot"],"paths":["new"],
        "review_snapshots":[{"snapshot":scoped["snapshot"],"paths":["new"]}],
        "exclude_paths":["tracked"],"subject":"test: plan fixture",
        "repository":"owner/demo","target_branch":"feature/main"
    });
    let index = fs::read(dir.join(".git/index")).unwrap();
    let plan = client.ok("git_prepare_delivery", args.clone());
    assert_eq!(plan, client.ok("git_prepare_delivery", args.clone()));
    assert_eq!(plan["authorized"], false);
    assert_eq!(plan["commit_parents"], json!([plan["head"]]));
    assert_eq!(plan["branch"], Value::Null);
    assert_eq!(plan["destination"]["target_branch"], "feature/main");
    assert_eq!(plan["destination"]["verified"], false);
    assert_eq!(plan["included_paths"], json!(["new"]));
    assert_eq!(plan["exclusions"], json!(["tracked"]));
    assert_eq!(plan["validated_review_snapshots"], 1);
    assert_eq!(plan["manifest"]["staged"][0][0], "tracked");
    assert_eq!(plan["manifest"]["unstaged"][0][0], "tracked");
    let oid = Command::new("git")
        .current_dir(dir)
        .args(["hash-object", "new"])
        .output()
        .unwrap();
    assert!(oid.status.success());
    assert_eq!(
        plan["manifest"]["untracked"],
        json!([[
            "new",
            "A",
            "000000",
            "100644",
            null,
            String::from_utf8_lossy(&oid.stdout).trim()
        ]])
    );
    assert_eq!(fs::read(dir.join(".git/index")).unwrap(), index);
    fs::write(dir.join("new"), "different").unwrap();
    client.reject("git_prepare_delivery", args.clone());
    let refreshed = client.ok("repo_snapshot", json!({"directory":dir}));
    let mut stale_review = args;
    stale_review["expected_snapshot"] = refreshed["snapshot"].clone();
    client.reject("git_prepare_delivery", stale_review);
}

#[test]
fn prepare_delivery_reports_recorded_octopus_merge_parents_in_linked_worktree() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    git(dir, &["init", "-b", "main"]);
    git(dir, &["commit", "--allow-empty", "-m", "root"]);
    let mut client = Client::new(dir);
    let root = client.ok("repo_inspect", json!({"directory":dir}))["head"].clone();
    git(dir, &["worktree", "add", "-b", "integration", "linked"]);
    let linked = dir.join("linked");
    let mut parents = Vec::new();
    for branch in ["alpha", "beta", "gamma"] {
        git(dir, &["checkout", "-b", branch, root.as_str().unwrap()]);
        fs::write(dir.join(branch), branch).unwrap();
        git(dir, &["add", branch]);
        git(dir, &["commit", "-m", branch]);
        parents.push(client.ok("repo_inspect", json!({"directory":dir}))["head"].clone());
    }
    fs::write(linked.join("integration"), "integration").unwrap();
    git(&linked, &["add", "integration"]);
    git(&linked, &["commit", "-m", "integration"]);
    parents.insert(
        0,
        client.ok("repo_inspect", json!({"directory":linked}))["head"].clone(),
    );
    git(&linked, &["merge", "--no-commit", "alpha", "beta", "gamma"]);
    let snapshot = client.ok("repo_snapshot", json!({"directory":linked}));
    let args = json!({
        "directory":linked,"expected_snapshot":snapshot["snapshot"],
        "subject":"merge: integrate fixture","repository":"owner/demo"
    });
    let plan = client.ok("git_prepare_delivery", args.clone());
    assert_eq!(plan["commit_parents"], json!(parents));
    let merge_head = dir.join(".git/worktrees/linked/MERGE_HEAD");
    fs::write(merge_head, format!("{}\n", root.as_str().unwrap())).unwrap();
    client.reject("git_prepare_delivery", args);
}

#[test]
fn stages_only_modified_tracked_files_under_literal_directories() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    git(dir, &["init", "-b", "main"]);
    fs::create_dir(dir.join("literal[*]")).unwrap();
    for name in ["literal[*]/tracked", "literal[*]/deleted", "outside"] {
        fs::write(dir.join(name), "before\n").unwrap();
    }
    git(dir, &["add", "."]);
    git(dir, &["commit", "-m", "fixture"]);
    fs::remove_file(dir.join("literal[*]/deleted")).unwrap();
    for name in ["literal[*]/tracked", "literal[*]/untracked", "outside"] {
        fs::write(dir.join(name), "after\n").unwrap();
    }
    let mut c = Client::start(dir, true);
    c.reject(
        "git_stage",
        json!({"directory":dir,"directory_scope":["../outside"]}),
    );
    c.reject(
        "git_stage",
        json!({"directory":dir,"directory_scope":["literal[*]"],"paths":["outside"]}),
    );
    let scope = json!({"directory":dir,"directory_scope":["literal[*]"]});
    assert_eq!(c.ok("git_stage", scope.clone())["ok"], true);
    let status = c.ok("repo_inspect", json!({"directory":dir}));
    assert_eq!(status["status"]["staged"], 2);
    assert_eq!(status["status"]["unstaged"], 1);
    assert_eq!(status["status"]["untracked"], 1);
    let index = fs::read(dir.join(".git/index")).unwrap();
    assert_eq!(c.ok("git_stage", scope)["ok"], true);
    assert_eq!(index, fs::read(dir.join(".git/index")).unwrap());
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
