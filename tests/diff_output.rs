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
            .current_dir(root)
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
fn fixture_git_child() {
    let temp = tempfile::tempdir().unwrap();
    let fixture = temp.path();
    git(fixture, &["init"]);
    fs::write(fixture.join("fixture-file"), "fixture\n").unwrap();
    git(fixture, &["add", "fixture-file"]);
    git(fixture, &["commit", "-m", "fixture"]);
    assert!(fixture.join(".git/index").is_file());
}

#[test]
fn fixture_git_ignores_poisoned_environment() {
    let temp = tempfile::tempdir().unwrap();
    let victim = temp.path().join("victim");
    fs::create_dir(&victim).unwrap();
    git(&victim, &["init"]);
    fs::write(victim.join("victim-file"), "victim\n").unwrap();
    git(&victim, &["add", "victim-file"]);
    git(&victim, &["commit", "-m", "victim"]);
    let index = fs::read(victim.join(".git/index")).unwrap();
    let head = fs::read(victim.join(".git/HEAD")).unwrap();
    let refs = fs::read_dir(victim.join(".git/refs/heads"))
        .unwrap()
        .map(|entry| {
            let path = entry.unwrap().path();
            (
                path.file_name().unwrap().to_owned(),
                fs::read(&path).unwrap(),
            )
        })
        .collect::<Vec<_>>();
    for redirect_repo in [true, false] {
        let mut child = Command::new(std::env::current_exe().unwrap());
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().to_uppercase().starts_with("GIT_") {
                child.env_remove(key);
            }
        }
        child
            .args(["--exact", "fixture_git_child", "--nocapture"])
            .env("GIT_FIXTURE_CHILD", &victim)
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "core.worktree")
            .env("GIT_CONFIG_VALUE_0", &victim);
        if redirect_repo {
            child
                .env("GIT_DIR", victim.join(".git"))
                .env("GIT_WORK_TREE", &victim)
                .env("GIT_INDEX_FILE", victim.join(".git/index"));
        }
        let output = child.output().unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{output:?}"
        );
    }
    assert_eq!(fs::read(victim.join("victim-file")).unwrap(), b"victim\n");
    assert!(!victim.join("fixture-file").exists());
    assert_eq!(fs::read(victim.join(".git/index")).unwrap(), index);
    assert_eq!(fs::read(victim.join(".git/HEAD")).unwrap(), head);
    for (name, before) in refs {
        assert_eq!(
            fs::read(victim.join(".git/refs/heads").join(name)).unwrap(),
            before
        );
    }
}

#[test]
fn diff_stat_paths_worktrees_and_index() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let repo = root.join("repo");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init"]);
    fs::write(repo.join("tracked"), "before\n").unwrap();
    git(&repo, &["add", "tracked"]);
    git(&repo, &["commit", "-m", "fixture"]);
    git(&repo, &["worktree", "add", "--detach", "../linked"]);
    let linked = root.join("linked");
    fs::write(repo.join("tracked"), "after\n").unwrap();
    fs::write(linked.join("tracked"), "linked\n").unwrap();
    let mut client = Client::new(&root);
    let mut paths = vec![repo.clone(), repo.join("..").join("repo"), linked.clone()];
    #[cfg(unix)]
    {
        let alias = root.join("alias");
        std::os::unix::fs::symlink(&repo, &alias).unwrap();
        paths.push(alias);
    }
    for path in paths {
        let index = if path == linked {
            repo.join(".git/worktrees/linked/index")
        } else {
            repo.join(".git/index")
        };
        let before = fs::read(&index).unwrap();
        let full = client.call(
            "repo_diff",
            json!({"directory":path,"format":"stat","max_bytes":65536}),
        );
        assert_ne!(full["isError"], true, "{full}");
        let full = &full["structuredContent"];
        assert_eq!(full["truncated"], false);
        let text = full["output"].as_str().unwrap();
        assert!(
            text.contains("tracked") && text.contains("1 file changed"),
            "{text}"
        );
        let bytes = full["bytes"].as_u64().unwrap() as usize;
        assert_eq!(bytes, text.len());
        let exact = client.call("repo_diff", json!({"directory":path,"max_bytes":bytes}));
        assert_eq!(exact["structuredContent"]["truncated"], false, "{exact}");
        let cut = client.call("repo_diff", json!({"directory":path,"max_bytes":5}));
        assert_eq!(cut["structuredContent"]["truncated"], true, "{cut}");
        assert_eq!(cut["structuredContent"]["bytes"], 5);
        assert_eq!(
            cut["structuredContent"]["output"].as_str().unwrap(),
            &text[..5]
        );
        assert_eq!(fs::read(index).unwrap(), before);
    }
}

#[test]
fn diff_limit_errors_are_context_specific() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    git(&root, &["init"]);
    let mut client = Client::new(&root);
    for (name, format) in [
        ("repo_diff", "stat"),
        ("repo_diff", "patch"),
        ("git_diff_check", "stat"),
    ] {
        for limit in [0, 65537] {
            let mut args = json!({"directory":root,"max_bytes":limit});
            if name == "repo_diff" {
                args["format"] = json!(format);
            }
            let result = client.call(name, args);
            let error = &result["structuredContent"]["error"];
            assert_eq!(result["isError"], true, "{result}");
            assert_eq!(error["code"], "invalid_params");
            let message = error["message"].as_str().unwrap();
            assert!(
                message.contains(&limit.to_string()) && message.contains("1..65536"),
                "{message}"
            );
            assert_eq!(
                message.contains("next_offset"),
                name == "repo_diff" && format == "patch"
            );
        }
        for limit in [1, 65536] {
            let mut args = json!({"directory":root,"max_bytes":limit});
            if name == "repo_diff" {
                args["format"] = json!(format);
            }
            let result = client.call(name, args);
            assert_ne!(result["isError"], true, "{result}");
        }
    }
}
