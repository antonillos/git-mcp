use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, Command, Stdio},
};

fn fixture_path() -> std::ffi::OsString {
    let path = std::env::var_os("PATH").unwrap();
    // Prefer system Git to developer tracking shims that require a real HOME.
    if cfg!(target_os = "macos") {
        return std::env::join_paths(
            std::iter::once("/usr/bin".into()).chain(std::env::split_paths(&path)),
        )
        .unwrap();
    }
    path
}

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
    fn spawn(root: &Path) -> Self {
        let mut c = Self(
            Command::new(env!("CARGO_BIN_EXE_git-mcp"))
                .env("PATH", fixture_path())
                .arg("--root")
                .arg(root)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap(),
        );
        let init = c.request(
            "initialize",
            json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}),
        );
        assert!(init["result"]["serverInfo"]["name"].is_string(), "{init}");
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

fn commit_file(dir: &Path, name: &str, contents: &str, message: &str) {
    fs::write(dir.join(name), contents).unwrap();
    git(dir, &["add", name]);
    git(dir, &["commit", "-m", message]);
}

#[test]
fn sync_tools_stay_read_only_and_list_remotes() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let dir = root.join("checkout");
    git(root, &["init", "-b", "main", "checkout"]);
    git(&dir, &["commit", "--allow-empty", "-m", "base"]);
    git(
        &dir,
        &[
            "remote",
            "add",
            "origin",
            "https://user:secret@example.com/owner/repo.git",
        ],
    );
    git(
        &dir,
        &["remote", "add", "upstream", "git@github.com:up/stream.git"],
    );
    git(
        &dir,
        &[
            "remote",
            "set-url",
            "--push",
            "origin",
            "git@github.com:owner/other.git",
        ],
    );
    git(&dir, &["config", "branch.main.remote", "upstream"]);
    git(&dir, &["config", "branch.main.merge", "refs/heads/main"]);

    let index = fs::read(dir.join(".git/index")).unwrap();
    let mut c = Client::spawn(root);
    let list = c.request("tools/list", json!({}));
    let tools = list["result"]["tools"].as_array().unwrap();
    for name in ["repo_remote_list", "repo_fetch", "repo_merge_preview"] {
        let tool = tools.iter().find(|t| t["name"] == name).unwrap();
        assert_eq!(tool["annotations"]["readOnlyHint"], true);
    }
    let remotes = c.ok("repo_remote_list", json!({"directory":dir}));
    let entries = remotes["remotes"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["name"], "origin");
    assert_eq!(
        entries[0]["fetch_url"],
        "https://example.com/owner/repo.git"
    );
    assert!(!remotes.to_string().contains("secret"));
    assert_eq!(entries[0]["push_url"], "git@github.com:owner/other.git");
    assert_eq!(entries[1]["name"], "upstream");
    assert_eq!(entries[1]["fetch_url"], "git@github.com:up/stream.git");
    assert_eq!(remotes["branch"], "main");
    assert_eq!(remotes["upstream"], "upstream/main");

    // Out-of-scope directories stay rejected, and unknown fields are refused.
    c.reject("repo_remote_list", json!({"directory":root}));
    c.reject("repo_remote_list", json!({"directory":dir,"urls":true}));
    assert_eq!(fs::read(dir.join(".git/index")).unwrap(), index);
}

#[test]
fn merge_preview_reports_conflicts_without_mutating() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let dir = root.join("repo");
    git(root, &["init", "-b", "main", "repo"]);
    commit_file(&dir, "f.txt", "a=1\nb=2\nc=3\n", "base");
    let base = git_expect(&dir, &["rev-parse", "HEAD"]);
    commit_file(&dir, "f.txt", "a=ours\nb=2\nc=3\n", "ours");
    let head_before = git_expect(&dir, &["rev-parse", "HEAD"]);
    git(&dir, &["checkout", "-q", "-b", "up", &base]);
    commit_file(&dir, "f.txt", "a=theirs\nb=2\nc=3\n", "theirs");
    commit_file(&dir, "g.txt", "ready\n", "theirs-2");
    git(&dir, &["checkout", "-q", "main"]);
    let up = git_expect(&dir, &["rev-parse", "up"]);

    let index = fs::read(dir.join(".git/index")).unwrap();
    let worktree = git_expect(&dir, &["status", "--porcelain=v2"]);
    let mut c = Client::spawn(root);
    let result = c.ok("repo_merge_preview", json!({"directory":dir,"commit":up}));
    assert_eq!(result["clean"], false);
    assert_eq!(result["head"], head_before);
    assert!(result["tree"].as_str().unwrap().len() == 40);
    assert_eq!(result["commit"], up);
    let conflicts = result["conflicts"].as_array().unwrap();
    assert_eq!(conflicts.len(), 1, "{result}");
    assert_eq!(conflicts[0]["path"], "f.txt");
    assert_eq!(conflicts[0]["hunks"], 1);
    assert!(!result.to_string().contains("ours"));
    assert!(!result.to_string().contains("theirs"));

    // A merge preview against a commit that merges cleanly returns the tree.
    let clean = c.ok("repo_merge_preview", json!({"directory":dir,"commit":base}));
    assert_eq!(clean["clean"], true);
    assert!(clean["tree"].as_str().unwrap().len() == 40);
    assert!(clean["conflicts"].is_null());

    c.reject(
        "repo_merge_preview",
        json!({"directory":dir,"commit":"--upload-pack=evil"}),
    );
    c.reject(
        "repo_merge_preview",
        json!({"directory":dir,"commit":"missing-ref"}),
    );
    assert_eq!(fs::read(dir.join(".git/index")).unwrap(), index);
    assert_eq!(git_expect(&dir, &["status", "--porcelain=v2"]), worktree);
    assert_eq!(git_expect(&dir, &["rev-parse", "HEAD"]), head_before);
}

#[test]
fn fetch_updates_only_tracking_refs_and_preserves_the_index() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    // Donor repository acting as the sync source.
    let donor = root.join("donor");
    git(root, &["init", "-b", "main", "donor"]);
    commit_file(&donor, "shared.txt", "one\n", "donor-1");
    let tip = git_expect(&donor, &["rev-parse", "HEAD"]);
    git(&donor, &["branch", "topic"]);
    // Local fetch target remote configured to the donor path.
    let dir = root.join("repo");
    git(root, &["init", "-b", "main", "repo"]);
    git(&dir, &["commit", "--allow-empty", "-m", "base"]);
    let donor_url = format!("file://{}", donor.display());
    git(&dir, &["remote", "add", "upstream", &donor_url]);
    git(&dir, &["config", "protocol.file.allow", "always"]);

    let index = fs::read(dir.join(".git/index")).unwrap();
    let worktree = git_expect(&dir, &["status", "--porcelain=v2"]);
    let mut c = Client::spawn(root);
    let fetched = c.ok(
        "repo_fetch",
        json!({"directory":dir,"remote":"upstream","refspec":format!("main:refs/remotes/upstream/main")}),
    );
    assert_eq!(fetched["ok"], true, "{fetched}");
    assert_eq!(fetched["source"]["remote"], "upstream");
    assert!(!fetched.to_string().contains("donor-1"));
    let refs = fetched["refs"].as_array().unwrap();
    assert_eq!(refs.len(), 1, "{fetched}");
    assert_eq!(refs[0]["ref"], "refs/remotes/upstream/main");
    assert_eq!(refs[0]["new"], true);
    assert_eq!(refs[0]["commit"], tip);
    assert!(fetched["fetch_head"].is_object() || fetched["fetch_head"].is_null());

    // Refetch reports no changes; new donor commits appear as updated refs.
    let again = c.ok(
        "repo_fetch",
        json!({"directory":dir,"remote":"upstream","refspec":"main:refs/remotes/upstream/main"}),
    );
    assert_eq!(again["refs"].as_array().unwrap().len(), 0);
    commit_file(&donor, "shared.txt", "two\n", "donor-2");
    let updated = git_expect(&donor, &["rev-parse", "HEAD"]);
    let changed = c.ok(
        "repo_fetch",
        json!({"directory":dir,"remote":"upstream","refspec":"main:refs/remotes/upstream/main"}),
    );
    let refs = changed["refs"].as_array().unwrap();
    assert_eq!(refs.len(), 1);
    assert_eq!(refs[0]["new"], false);
    assert_eq!(refs[0]["commit"], updated);

    // Branches outside the explicit refspec stay untouched, except those the
    // plain fetch itself created (upstream/HEAD may also appear from symref setup).
    let probe_topic = Command::new("git")
        .current_dir(&dir)
        .env_clear()
        .env("PATH", fixture_path())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args(["rev-parse", "--verify", "-q", "refs/remotes/upstream/topic"])
        .output()
        .unwrap();
    assert!(
        !probe_topic.status.success(),
        "topic must not exist: {:?}",
        String::from_utf8_lossy(&probe_topic.stdout)
    );

    // URL arguments refuse local file schemes: local sources go through named remotes only.
    let reply = c.call("repo_fetch", json!({"directory":dir,"url":donor_url}));
    assert_eq!(reply["result"]["isError"], true, "{reply}");
    let error = &reply["result"]["structuredContent"]["error"];
    assert_eq!(error["code"], "invalid_params", "{reply}");
    assert!(!reply.to_string().contains(&donor_url));

    // Destinations outside refs/remotes are refused, including HEAD.
    c.reject(
        "repo_fetch",
        json!({"directory":dir,"remote":"upstream","refspec":"main:refs/heads/evil"}),
    );
    c.reject(
        "repo_fetch",
        json!({"directory":dir,"remote":"upstream","refspec":"main:HEAD"}),
    );
    c.reject(
        "repo_fetch",
        json!({"directory":dir,"remote":"upstream","refspec":"main"}),
    );
    c.reject(
        "repo_fetch",
        json!({"directory":dir,"remote":"missing","refspec":"main:refs/remotes/up/main"}),
    );
    c.reject(
        "repo_fetch",
        json!({"directory":dir,"url":"file:///local/repo"}),
    );
    c.reject(
        "repo_fetch",
        json!({"directory":dir,"remote":"upstream","url":donor_url}),
    );
    // A plain fetch refuses remotes whose configured refspecs write outside
    // refs/remotes, whatever the repository configuration says.
    git(
        &dir,
        &[
            "config",
            "remote.upstream.fetch",
            "+refs/heads/*:refs/heads/evil",
        ],
    );
    c.reject("repo_fetch", json!({"directory":dir,"remote":"upstream"}));
    git(
        &dir,
        &[
            "config",
            "remote.upstream.fetch",
            "+refs/heads/*:refs/remotes/upstream/*",
        ],
    );

    // A plain fetch of a named remote applies its configured refspec, including
    // the topic branch and possible HEAD symref.
    let plain = c.ok("repo_fetch", json!({"directory":dir,"remote":"upstream"}));
    assert_eq!(plain["ok"], true);
    let plain_refs = plain["refs"].as_array().unwrap();
    assert!(
        plain_refs
            .iter()
            .any(|r| r["ref"] == "refs/remotes/upstream/topic" && r["new"] == true),
        "{plain}"
    );
    assert!(
        plain_refs
            .iter()
            .all(|r| r["ref"] != "refs/remotes/upstream/main"),
        "{plain}"
    );
    assert_eq!(fs::read(dir.join(".git/index")).unwrap(), index);
    assert_eq!(git_expect(&dir, &["status", "--porcelain=v2"]), worktree);
    let heads = git_expect(
        &dir,
        &["for-each-ref", "--format=%(refname)", "refs/heads/**"],
    );
    assert_eq!(
        heads, "refs/heads/main",
        "no local heads beyond the repo's own main"
    );
    assert!(
        git_expect(
            &dir,
            &["for-each-ref", "--format=%(refname)", "refs/remotes/**"]
        )
        .contains("refs/remotes/upstream/topic"),
        "topic must exist after the plain fetch"
    );
    assert_eq!(
        git_expect(&dir, &["rev-parse", "refs/remotes/upstream/main"]),
        updated
    );
}

#[test]
fn fetch_stays_scoped_with_linked_worktrees() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let dir = root.join("repo");
    let linked = root.join("linked");
    git(root, &["init", "-b", "main", "repo"]);
    git(&dir, &["commit", "--allow-empty", "-m", "base"]);
    git(
        &dir,
        &["worktree", "add", "-b", "topic", linked.to_str().unwrap()],
    );
    git(&linked, &["commit", "--allow-empty", "-m", "topic-base"]);
    let donor = root.join("donor");
    git(root, &["init", "-b", "main", "donor"]);
    commit_file(&donor, "d.txt", "one\n", "donor");
    let donor_url = format!("file://{}", donor.display());

    let index_path = dir.join(".git/worktrees/linked/index");
    let index = fs::read(&index_path).unwrap();
    let mut c = Client::spawn(root);
    let remotes = c.ok("repo_remote_list", json!({"directory":linked}));
    assert!(remotes["remotes"].as_array().unwrap().is_empty());
    git(&linked, &["remote", "add", "shared", &donor_url]);
    let fetched = c.ok(
        "repo_fetch",
        json!({"directory":linked,"remote":"shared","refspec":"main:refs/remotes/shared/main"}),
    );
    assert_eq!(fetched["ok"], true, "{fetched}");
    assert_eq!(
        git_expect(&linked, &["rev-parse", "refs/remotes/shared/main"]),
        git_expect(&donor, &["rev-parse", "HEAD"]),
    );
    c.reject("repo_fetch", json!({"directory":root}));
    assert_eq!(fs::read(&index_path).unwrap(), index);
}

fn git_expect(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .env_clear()
        .env("PATH", fixture_path())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{:?} {:?}", args, out);
    String::from_utf8(out.stdout).unwrap().trim_end().to_owned()
}
