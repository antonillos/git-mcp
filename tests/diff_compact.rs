use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, Command, Stdio},
};

fn fixture_path() -> std::ffi::OsString {
    let path = std::env::var_os("PATH").unwrap();
    if cfg!(target_os = "macos") {
        return std::env::join_paths(
            std::iter::once("/usr/bin".into()).chain(std::env::split_paths(&path)),
        )
        .unwrap();
    }
    path
}

fn git(path: &Path, args: &[&str]) -> String {
    let result = Command::new("git")
        .current_dir(path)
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
    assert!(result.status.success(), "{result:?}");
    String::from_utf8(result.stdout).unwrap().trim().to_owned()
}

fn fixture() -> tempfile::TempDir {
    let fixture = tempfile::tempdir().unwrap();
    let dir = fixture.path();
    git(dir, &["init", "-b", "main"]);
    fs::write(dir.join("with space"), "first\nbefore\nlast\n").unwrap();
    fs::write(dir.join("other"), "other baseline\n").unwrap();
    git(dir, &["add", "--", "with space", "other"]);
    git(dir, &["commit", "-m", "baseline"]);
    fixture
}

struct Client {
    child: Child,
    out: BufReader<std::process::ChildStdout>,
}

impl Client {
    fn new(root: &Path) -> Self {
        Self::with_path(root, fixture_path())
    }

    fn with_path(root: &Path, path: std::ffi::OsString) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_git-mcp"))
            .env("PATH", path)
            .args(["--root", root.to_str().unwrap()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        let mut client = Self { child, out };
        client.request(
            "initialize",
            json!({"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test","version":"1"}}),
        );
        client.send(json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
        client
    }

    fn send(&mut self, message: Value) {
        writeln!(self.child.stdin.as_mut().unwrap(), "{message}").unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.send(json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}));
        let mut line = String::new();
        self.out.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }

    fn call(&mut self, method: &str, args: Value) -> Value {
        self.request("tools/call", json!({"name":method,"arguments":args}))["result"].clone()
    }

    fn ok(&mut self, method: &str, args: Value) -> Value {
        let result = self.call(method, args);
        assert!(result["structuredContent"].is_object(), "{result}");
        assert_ne!(result["isError"], true, "{result}");
        result["structuredContent"].clone()
    }

    fn reject(&mut self, args: Value, message: &str) {
        let result = self.call("repo_diff", args);
        assert_eq!(result["isError"], true, "{result}");
        let error = &result["structuredContent"]["error"];
        assert_eq!(error["code"], "invalid_params");
        assert!(
            error["message"].as_str().unwrap().contains(message),
            "{error}"
        );
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        let _ = self.child.wait();
    }
}

#[test]
fn manifest_uses_full_ids_for_each_comparison() {
    let fixture = fixture();
    let dir = fixture.path();
    let original = git(dir, &["rev-parse", "HEAD:with space"]);
    fs::write(dir.join("with space"), "first\nstaged\nlast\n").unwrap();
    git(dir, &["add", "--", "with space"]);
    let staged = git(dir, &["rev-parse", ":with space"]);
    fs::write(dir.join("with space"), "first\nworking\nlast\n").unwrap();
    let worktree = git(dir, &["hash-object", "--no-filters", "--", "with space"]);
    let mut client = Client::new(dir);
    for (mode, base, old, new) in [
        ("unstaged", None, &staged, &worktree),
        ("staged", None, &original, &staged),
        ("base", Some("main"), &original, &worktree),
    ] {
        let result = client.ok(
            "repo_diff",
            json!({"directory":dir,"mode":mode,"base":base,"format":"manifest","paths":["with space"]}),
        );
        assert_eq!(result["truncated"], false);
        assert_eq!(
            result["entries"],
            json!([["with space", "M", "100644", "100644", old, new]])
        );
    }

    let tiny = client.ok(
        "repo_diff",
        json!({"directory":dir,"format":"manifest","max_bytes":1}),
    );
    assert_eq!(tiny["truncated"], true);
    assert_eq!(tiny["entries"], json!([]));
}

#[test]
fn manifest_and_hunks_use_focused_literal_paths() {
    let fixture = fixture();
    let dir = fixture.path();
    fs::write(dir.join("with space"), "first\nnew\nlast\n").unwrap();
    fs::remove_file(dir.join("other")).unwrap();
    let mut client = Client::new(dir);
    let result = client.ok("repo_diff", json!({"directory":dir,"format":"manifest"}));
    assert_eq!(result["entries"][0][0], "other");
    assert_eq!(result["entries"][0][1], "D");
    assert_eq!(result["entries"][0][3], "000000");
    assert!(result["entries"][0][5].is_null());

    let result = client.ok(
        "repo_diff",
        json!({"directory":dir,"format":"hunks","paths":["with space"]}),
    );
    let output = result["output"].as_str().unwrap();
    assert!(output.contains("with space"));
    assert!(output.contains("\n@@ -2 +2 @@"));
    assert!(output.contains("\n-before\n+new\n"));
    assert!(!output.contains("\n first"));
    assert!(!output.contains("\nindex "));
    assert!(!output.contains("other"));
    let tiny = client.ok(
        "repo_diff",
        json!({"directory":dir,"format":"hunks","max_bytes":1}),
    );
    assert_eq!(tiny["truncated"], true);
    assert_eq!(tiny["output"], "");
}

#[test]
fn incremental_diff_filters_paths_even_when_an_existing_diff_remains() {
    let fixture = fixture();
    let dir = fixture.path();
    fs::write(dir.join("other"), "existing changes\n").unwrap();
    let mut client = Client::new(dir);
    let snapshot = client.ok("repo_snapshot", json!({"directory":dir,"token_only":true}));
    let token = &snapshot["snapshot"];
    for format in ["manifest", "stat", "patch", "hunks"] {
        let result = client.ok(
            "repo_diff",
            json!({"directory":dir,"format":format,"since_snapshot":token}),
        );
        assert_eq!(result["bytes"], 0, "{result}");
    }
    fs::remove_file(dir.join("with space")).unwrap();
    let result = client.ok(
        "repo_diff",
        json!({"directory":dir,"format":"manifest","since_snapshot":token}),
    );
    assert_eq!(result["entries"].as_array().unwrap().len(), 1);
    assert_eq!(result["entries"][0][0], "with space");
    assert_eq!(result["entries"][0][1], "D");
    let filtered = client.ok(
        "repo_diff",
        json!({"directory":dir,"format":"manifest","since_snapshot":token,"paths":["other"]}),
    );
    assert_eq!(filtered["entries"], json!([]));
}

#[test]
fn scoped_snapshot_cannot_filter_a_full_incremental_diff() {
    let fixture = fixture();
    let dir = fixture.path();
    let mut client = Client::new(dir);
    let scoped = client.ok(
        "repo_snapshot",
        json!({"directory":dir,"scope":"all","paths":["with space"],"token_only":true}),
    );
    let reply = client.call(
        "repo_diff",
        json!({"directory":dir,"format":"manifest","since_snapshot":scoped["snapshot"]}),
    );
    assert_eq!(reply["isError"], true, "{reply}");
    let error = &reply["structuredContent"]["error"];
    assert!(
        error["message"].as_str().unwrap().contains("snapshot"),
        "{error}"
    );
}

#[test]
fn missing_manifest_recovers_without_claiming_old_changes() {
    let fixture = fixture();
    let dir = fixture.path();
    let mut first = Client::new(dir);
    let token =
        first.ok("repo_snapshot", json!({"directory":dir,"token_only":true}))["snapshot"].clone();
    let mut second = Client::new(dir);
    assert_eq!(
        second.ok("repo_diff", json!({"directory":dir,"since_snapshot":token}))["bytes"],
        0
    );
    fs::write(dir.join("other"), "new change\n").unwrap();
    second.reject(
        json!({"directory":dir,"since_snapshot":token}),
        "omit since_snapshot",
    );
    assert!(
        second.ok("repo_diff", json!({"directory":dir,"format":"patch"}))["bytes"]
            .as_u64()
            .unwrap()
            > 0
    );
}

#[test]
fn large_patch_pages_and_untracked_inventory_preserve_index() {
    let fixture = fixture();
    let dir = fixture.path();
    fs::write(dir.join("with space"), "large change\n".repeat(9000)).unwrap();
    fs::write(dir.join("untracked"), "new file\n").unwrap();
    let index = fs::read(dir.join(".git/index")).unwrap();
    let mut client = Client::new(dir);
    let snapshot = client.ok("repo_snapshot", json!({"directory":dir}));
    assert!(
        snapshot["changed_paths"]
            .as_array()
            .unwrap()
            .contains(&json!("untracked"))
    );
    assert_eq!(
        client.ok(
            "repo_diff",
            json!({"directory":dir,"paths":["untracked"],"format":"patch"})
        )["bytes"],
        0
    );
    for format in ["stat", "hunks"] {
        client.reject(
            json!({"directory":dir,"format":format,"paginate":true}),
            "format patch",
        );
    }
    for limit in [100000, 131072, 200000] {
        client.reject(
            json!({"directory":dir,"format":"patch","max_bytes":limit}),
            "1..65536",
        );
    }
    let mut page = client.ok(
        "repo_diff",
        json!({"directory":dir,"format":"patch","paginate":true,"max_bytes":65536}),
    );
    let mut total = 0;
    while page["next_cursor"].is_string() {
        total += page["bytes"].as_u64().unwrap();
        page = client.ok(
            "repo_diff",
            json!({"directory":dir,"cursor":page["next_cursor"],"max_bytes":65536}),
        );
    }
    total += page["bytes"].as_u64().unwrap();
    assert!(total > 65536);
    assert_eq!(fs::read(dir.join(".git/index")).unwrap(), index);
}

#[test]
fn manifest_cursor_pages_full_rows_and_checks_source() {
    let fixture = fixture();
    let main = fixture.path();
    let linked = main.join("linked");
    let dir = linked.as_path();
    git(
        main,
        &["worktree", "add", "--detach", dir.to_str().unwrap()],
    );
    fs::write(dir.join("with space"), "change one").unwrap();
    fs::write(dir.join("other"), "change two").unwrap();
    let index_path = git(
        dir,
        &["rev-parse", "--path-format=absolute", "--git-path", "index"],
    );
    let index = fs::read(&index_path).unwrap();
    let mut client = Client::new(main);
    let whole = client.ok("repo_diff", json!({"directory":dir,"format":"manifest"}));
    let first = client.ok(
        "repo_diff",
        json!({"directory":dir,"format":"manifest","paginate":true,"max_bytes":125}),
    );
    let cursor = &first["next_cursor"];
    assert_eq!(first["entries"], json!([whole["entries"][0]]));
    assert_eq!(first["columns"], whole["columns"]);
    assert_eq!(first["truncated"], true);
    assert!(first["bytes"].as_u64().unwrap() <= 125);
    client.reject(
        json!({"directory":dir,"cursor":cursor,"max_bytes":1}),
        "complete manifest row",
    );
    client.reject(
        json!({"directory":dir,"cursor":cursor,"format":"patch"}),
        "Use only directory",
    );
    client.reject(
        json!({"directory":dir,"cursor":cursor,"max_bytes":65537}),
        "use the same cursor",
    );
    client.reject(
        json!({"directory":dir,"format":"manifest","max_bytes":65537}),
        "paginate with format manifest",
    );
    client.reject(json!({"directory":main,"cursor":cursor}), "stale");
    let second = client.ok("repo_diff", json!({"directory":dir,"cursor":cursor}));
    assert_eq!(second["entries"], json!([whole["entries"][1]]));
    assert_eq!(second["next_cursor"], Value::Null);
    fs::write(dir.join("other"), "other edit").unwrap();
    client.reject(json!({"directory":dir,"cursor":cursor}), "stale");
    assert_eq!(fs::read(index_path).unwrap(), index);
}

#[cfg(unix)]
#[test]
fn patch_timeout_identifies_diff_and_suggests_narrowing_paths() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = fixture();
    let dir = fixture.path();
    let bin = tempfile::tempdir().unwrap();
    let shim = bin.path().join("git");
    fs::write(
        &shim,
        "#!/bin/sh\ncase \" $* \" in *\" diff \"*) exec sleep 30;; esac\nexec /usr/bin/git \"$@\"\n",
    )
    .unwrap();
    fs::set_permissions(shim, fs::Permissions::from_mode(0o700)).unwrap();
    let path = std::env::join_paths(
        std::iter::once(bin.path().to_path_buf()).chain(std::env::split_paths(&fixture_path())),
    )
    .unwrap();
    let mut client = Client::with_path(dir, path);
    let result = client.call(
        "repo_diff",
        json!({"directory":dir,"format":"patch","paths":["with space"]}),
    );
    assert_eq!(result["isError"], true, "{result}");
    assert_eq!(
        result["structuredContent"]["error"],
        json!({"code":"timeout","message":"Git diff timed out; narrow paths and retry"}),
    );
}

#[test]
fn invalid_diff_modes_name_supported_comparisons_and_inventory() {
    let fixture = fixture();
    let dir = fixture.path();
    let mut client = Client::new(dir);
    for mode in ["worktree", "untracked"] {
        let reply = client.call("repo_diff", json!({"directory":dir,"mode":mode}));
        assert_eq!(reply["isError"], true);
        let error = &reply["structuredContent"]["error"];
        assert_eq!(error["code"], "invalid_params");
        let message = error["message"].as_str().unwrap();
        for word in [mode, "unstaged", "staged", "base", "repo_untracked"] {
            assert!(message.contains(word), "{message}");
        }
    }
}

#[test]
fn untracked_inventory_pages_paths_in_a_linked_worktree() {
    let fixture = fixture();
    let dir = fixture.path();
    let linked = dir.join("linked");
    git(
        dir,
        &["worktree", "add", "--detach", linked.to_str().unwrap()],
    );
    fs::write(linked.join(".gitignore"), "ignored*\n").unwrap();
    git(&linked, &["add", "--", ".gitignore"]);
    fs::write(linked.join("ignored.log"), "skip").unwrap();
    fs::write(linked.join("other"), "tracked edit").unwrap();
    for number in 0..70 {
        fs::write(linked.join(format!("untracked-{number:02}")), "content").unwrap();
    }
    let linked_index = git(
        &linked,
        &["rev-parse", "--path-format=absolute", "--git-path", "index"],
    );
    let index = fs::read(&linked_index).unwrap();
    let mut client = Client::new(dir);

    let first = client.ok("repo_untracked", json!({"directory":linked,"max_bytes":33}));
    assert_eq!(first["total"], 70);
    assert_eq!(first["paths"], json!(["untracked-00", "untracked-01"]));
    assert_eq!(first["bytes"], 29);
    let cursor = &first["next_cursor"];
    let rejected = client.call("repo_untracked", json!({"directory":dir,"cursor":cursor}));
    assert_eq!(rejected["isError"], true);
    let tiny = client.call(
        "repo_untracked",
        json!({"directory":linked,"cursor":cursor,"max_bytes":1}),
    );
    assert_eq!(tiny["isError"], true);
    let oversize = client.call(
        "repo_untracked",
        json!({"directory":linked,"cursor":cursor,"max_bytes":65537}),
    );
    assert_eq!(oversize["isError"], true);
    assert!(
        oversize["structuredContent"]["error"]["message"]
            .as_str()
            .unwrap()
            .contains("next_cursor")
    );

    // Bytes in untracked files do not affect a cursor over path names.
    fs::write(linked.join("untracked-00"), "new content").unwrap();
    let middle = client.ok(
        "repo_untracked",
        json!({"directory":linked,"cursor":cursor}),
    );
    assert_eq!(middle["paths"].as_array().unwrap().len(), 64);
    assert_eq!(middle["paths"][0], "untracked-02");
    let last = client.ok(
        "repo_untracked",
        json!({"directory":linked,"cursor":middle["next_cursor"]}),
    );
    assert_eq!(
        last["paths"],
        json!([
            "untracked-66",
            "untracked-67",
            "untracked-68",
            "untracked-69"
        ])
    );
    assert_eq!(last["next_cursor"], Value::Null);

    fs::remove_file(linked.join("untracked-00")).unwrap();
    let stale = client.call(
        "repo_untracked",
        json!({"directory":linked,"cursor":cursor}),
    );
    assert_eq!(stale["isError"], true);
    assert_eq!(fs::read(linked_index).unwrap(), index);
}

#[test]
fn cursor_rejects_changes_outside_the_displayed_diff() {
    let fixture = fixture();
    let dir = fixture.path();
    fs::write(dir.join("with space"), "changed\n").unwrap();
    let mut client = Client::new(dir);
    let page = client.ok(
        "repo_diff",
        json!({"directory":dir,"format":"patch","paths":["with space"],"paginate":true,"max_bytes":20}),
    );
    assert!(page["next_cursor"].is_string());
    fs::write(dir.join("untracked"), "outside the displayed diff").unwrap();
    client.reject(
        json!({"directory":dir,"cursor":page["next_cursor"]}),
        "stale",
    );
}

fn first_page(client: &mut Client, dir: &Path) -> Value {
    client.ok(
        "repo_diff",
        json!({"directory":dir,"format":"patch","paginate":true,"max_bytes":37}),
    )
}

#[test]
fn cursor_pages_reassemble_utf8_and_reject_stale_contents() {
    let fixture = fixture();
    let dir = fixture.path();
    let update = format!("{}\n", "á💡".repeat(32));
    fs::write(dir.join("with space"), &update).unwrap();
    let index = fs::read(dir.join(".git/index")).unwrap();
    let mut client = Client::new(dir);
    let full = client.ok("repo_diff", json!({"directory":dir,"format":"patch"}));
    let first = first_page(&mut client, dir);
    let cursor = &first["next_cursor"];
    assert!(cursor.is_string());
    let mut page = first.clone();
    let mut output = String::new();
    for _ in 0..64 {
        let text = page["output"].as_str().unwrap();
        assert_eq!(page["bytes"], text.len());
        output.push_str(text);
        if page["next_cursor"].is_null() {
            break;
        }
        page = client.ok(
            "repo_diff",
            json!({"directory":dir,"cursor":page["next_cursor"],"max_bytes":37}),
        );
    }
    assert_eq!(output, full["output"].as_str().unwrap());
    assert_eq!(fs::read(dir.join(".git/index")).unwrap(), index);
    client.reject(
        json!({"directory":dir,"cursor":cursor,"paths":["other"]}),
        "Use only directory",
    );
    let mut fresh_client = Client::new(dir);
    let new = first_page(&mut fresh_client, dir);
    assert_ne!(&new["next_cursor"], cursor);
    fresh_client.reject(json!({"directory":dir,"cursor":cursor}), "stale");

    fs::write(dir.join("with space"), update.replace('á', "ä")).unwrap();
    client.reject(json!({"directory":dir,"cursor":cursor}), "stale");
}

#[test]
fn cursor_rejects_another_checkout_and_a_moved_base() {
    let fixture = fixture();
    let dir = fixture.path();
    let linked_fixture = tempfile::tempdir_in(dir.parent().unwrap()).unwrap();
    let linked = linked_fixture.path().join("checkout");
    git(
        dir,
        &["worktree", "add", "--detach", linked.to_str().unwrap()],
    );
    let mut client = Client::new(dir.parent().unwrap());
    fs::write(dir.join("with space"), "working tree\n").unwrap();
    let first = first_page(&mut client, dir);
    client.reject(
        json!({"directory":linked,"cursor":first["next_cursor"]}),
        "stale",
    );

    git(dir, &["branch", "comparison"]);
    git(dir, &["commit", "--allow-empty", "-m", "another"]);
    let base_page = client.ok(
        "repo_diff",
        json!({"directory":dir,"format":"patch","mode":"base","base":"comparison","paginate":true,"max_bytes":20}),
    );
    git(dir, &["branch", "-f", "comparison", "HEAD"]);
    client.reject(
        json!({"directory":dir,"cursor":base_page["next_cursor"]}),
        "stale",
    );
}

#[test]
fn cursor_rejects_replaced_base_with_unchanged_head() {
    let fixture = fixture();
    let dir = fixture.path();
    let base = git(dir, &["rev-parse", "HEAD"]);
    fs::write(dir.join("with space"), "replacement base\n").unwrap();
    git(dir, &["add", "--", "with space"]);
    git(dir, &["commit", "-m", "replacement"]);
    let replacement = git(dir, &["rev-parse", "HEAD"]);
    fs::write(dir.join("with space"), "current head\n").unwrap();
    git(dir, &["add", "--", "with space"]);
    git(dir, &["commit", "-m", "head"]);
    let head = git(dir, &["rev-parse", "HEAD"]);
    let mut client = Client::new(dir);
    let page = client.ok(
        "repo_diff",
        json!({"directory":dir,"format":"patch","mode":"base","base":base,"paginate":true,"max_bytes":20}),
    );
    assert!(page["next_cursor"].is_string());
    git(dir, &["replace", &base, &replacement]);
    assert_eq!(git(dir, &["rev-parse", "HEAD"]), head);
    client.reject(
        json!({"directory":dir,"cursor":page["next_cursor"]}),
        "stale",
    );
}

#[test]
fn inspection_summarizes_only_sides_with_changes() {
    let fixture = fixture();
    let dir = fixture.path();
    let mut client = Client::new(dir);
    let clean = client.ok("repo_inspect", json!({"directory":dir,"summary":true}));
    assert_eq!(clean["unstaged_stat"], "");
    assert_eq!(clean["staged_stat"], "");
    let compact = client.ok(
        "repo_inspect",
        json!({"directory":dir,"summary":true,"compact":true}),
    );
    let compact = compact.as_object().unwrap();
    for field in ["directory", "base", "staged_stat", "unstaged_stat"] {
        assert!(!compact.contains_key(field));
    }
    assert_eq!(compact["status"], clean["status"]);

    fs::write(dir.join("with space"), "staged\n").unwrap();
    git(dir, &["add", "--", "with space"]);
    let staged = client.ok("repo_inspect", json!({"directory":dir,"summary":true}));
    assert_eq!(staged["unstaged_stat"], "");
    assert!(
        staged["staged_stat"]
            .as_str()
            .unwrap()
            .contains("1 file changed")
    );
}
