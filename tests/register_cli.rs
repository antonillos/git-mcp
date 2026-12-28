use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

const BIN: &str = "/bin/git-mcp";
const NESTED: &str =
    r#"{"mcp":{"servers":{"git-mcp":{"type":"local","command":["/bin/git-mcp"]}}}}"#;

struct Fixture {
    _temp: tempfile::TempDir,
    home: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        fs::create_dir(home.join("opencode")).unwrap();
        Self { _temp: temp, home }
    }

    fn root(&self) -> &str {
        self.home.to_str().unwrap()
    }

    fn directory(&self, name: &str) -> String {
        let path = self.home.join(name);
        fs::create_dir(&path).unwrap();
        path.into_os_string().into_string().unwrap()
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_git-mcp"))
            .args(["register", BIN])
            .args(args)
            .env("CODEX_HOME", &self.home)
            .env("XDG_CONFIG_HOME", &self.home)
            .output()
            .unwrap()
    }

    fn ok(&self, args: &[&str]) {
        let output = self.run(args);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.stdout.is_empty());
        assert!(output.stderr.is_empty());
    }

    fn error(&self, args: &[&str], message: &str) -> String {
        let output = self.run(args);
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains(message), "{stderr}");
        stderr
    }

    fn put(&self, path: &str, text: &str) {
        fs::write(self.home.join(path), text).unwrap();
    }

    fn get(&self, path: &str) -> String {
        fs::read_to_string(self.home.join(path)).unwrap()
    }

    fn previous(&self, args: &[&str]) -> String {
        let command = [vec![BIN], args.to_vec()].concat();
        let text = json!({"mcp": {"git-mcp": {"type": "local", "command": command}}}).to_string();
        self.put(JSON, &text);
        text
    }

    fn command(&self) -> Value {
        serde_json::from_str::<Value>(&self.get(JSON)).unwrap()["mcp"]["git-mcp"]["command"].clone()
    }
}

const TOML: &str = "config.toml";
const JSON: &str = "opencode/opencode.json";
const JSONC: &str = "opencode/opencode.jsonc";

#[test]
fn missing_binary_names_required_positional() {
    let result = Command::new(env!("CARGO_BIN_EXE_git-mcp"))
        .arg("register")
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(2));
    let stderr = String::from_utf8(result.stderr).unwrap();
    assert!(stderr.contains("required arguments"), "{stderr}");
    assert!(stderr.contains("<binary>"), "{stderr}");
    assert!(!stderr.contains("Registration failed"));
}

#[test]
fn validates_explicit_roots_without_revalidating_inherited_roots() {
    let f = Fixture::new();
    let missing = f.home.join("missing");
    let file = f.home.join("file");
    fs::write(&file, "").unwrap();
    f.error(&["--root", "."], "Expected an absolute root directory");
    for path in [&missing, &file] {
        f.error(&["--root", path.to_str().unwrap()], "Expected a directory");
    }
    assert!(!f.home.join(TOML).exists());
    f.previous(&[
        "--root",
        "relative/legacy",
        "--root",
        missing.to_str().unwrap(),
    ]);
    f.ok(&["--root", f.root()]);
    assert_eq!(
        f.command(),
        json!([
            BIN,
            "--root",
            "relative/legacy",
            "--root",
            missing,
            "--root",
            f.root()
        ])
    );
}

#[test]
fn flat_registration_in_jsonc_wins_over_unowned_json_and_nested_servers() {
    let f = Fixture::new();
    f.put(JSON, "{}");
    f.put(
        JSONC,
        r#"{"mcp":{"git-mcp":{"type":"local","command":["/bin/git-mcp"]},"servers":{"other":{}}}}"#,
    );
    f.ok(&["--root", f.root()]);
    assert_eq!(f.get(JSON), "{}");
    let value: Value = serde_json::from_str(&f.get(JSONC)).unwrap();
    assert_eq!(
        value["mcp"]["git-mcp"]["command"],
        json!([BIN, "--root", f.root()])
    );
    assert_eq!(value["mcp"]["servers"], json!({"other": {}}));
}

#[test]
fn rejects_two_layouts_in_one_file_and_split_layouts_across_files() {
    let f = Fixture::new();
    let entry = json!({"type": "local", "command": [BIN]});
    let both = json!({"mcp": {"git-mcp": entry, "servers": {"git-mcp": entry}}}).to_string();
    f.put(JSON, &both);
    f.error(&["--root", f.root()], "Duplicate git-mcp registrations");
    assert_eq!(f.get(JSON), both);
    assert!(!f.home.join(TOML).exists());
    f.previous(&[]);
    f.put(JSONC, NESTED);
    f.error(&["--root", f.root()], "Duplicate git-mcp registrations");
    assert!(!f.home.join(TOML).exists());
}

#[cfg(unix)]
#[test]
fn refuses_symlinks_in_configuration_parent_chain() {
    let f = Fixture::new();
    let target = f.home.join("target");
    fs::create_dir(&target).unwrap();
    let alias = f.home.join("alias");
    std::os::unix::fs::symlink(&target, &alias).unwrap();
    for (variable, home) in [
        ("CODEX_HOME", alias.join("missing")),
        ("XDG_CONFIG_HOME", alias.join("missing")),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_git-mcp"))
            .args(["register", BIN, "--root", f.root()])
            .env("CODEX_HOME", &f.home)
            .env("XDG_CONFIG_HOME", &f.home)
            .env(variable, home)
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("Refusing symlinked configuration")
        );
        assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
        assert!(!f.home.join(TOML).exists());
        assert!(!f.home.join(JSON).exists());
    }
}

#[test]
fn malformed_toml_and_json_report_location_without_document_content() {
    let f = Fixture::new();
    for (file, text, line) in [
        (
            TOML,
            "# comment\nprivate_marker = [\"private_value\" }\n",
            2,
        ),
        (JSON, "{\n\"private_marker\": \"private_value\" ]\n}", 2),
    ] {
        f.put(file, text);
        let error = f.error(&["--root", f.root()], &format!("line {line}, column "));
        assert!(error.contains(f.home.join(file).to_str().unwrap()));
        assert!(!error.contains("private_marker"));
        assert!(!error.contains("private_value"));
        fs::remove_file(f.home.join(file)).unwrap();
    }
}

#[test]
fn rejects_fresh_registration_without_roots() {
    let f = Fixture::new();
    f.error(&[], "Expected at least one root directory");
    assert!(!f.home.join(TOML).exists());
    assert!(!f.home.join(JSON).exists());
    assert!(!f.home.join(JSONC).exists());
}

#[test]
fn rejects_new_opencode_registration_without_roots_when_codex_is_configured() {
    let f = Fixture::new();
    f.ok(&["--root", f.root()]);
    let codex = f.get(TOML);
    fs::remove_file(f.home.join(JSON)).unwrap();

    f.error(&[], "Expected at least one root directory");

    assert_eq!(f.get(TOML), codex);
    assert!(!f.home.join(JSON).exists());
    assert!(!f.home.join(JSONC).exists());
}

#[test]
fn fresh_registration_is_read_only() {
    let f = Fixture::new();
    f.ok(&["--root", f.root()]);
    for name in [TOML, JSON] {
        assert!(f.get(name).contains("--root"));
        assert!(!f.get(name).contains("--allow-write"));
    }
}

#[test]
fn duplicate_registration_preserves_both_files() {
    let f = Fixture::new();
    f.put(JSON, NESTED);
    f.put(JSONC, NESTED);
    f.error(&["--root", f.root()], "Duplicate git-mcp registrations");
    assert!(!f.home.join(TOML).exists());
    assert_eq!(f.get(JSON), NESTED);
    assert_eq!(f.get(JSONC), NESTED);
}

#[test]
fn coexisting_files() {
    for owner in [Some(JSON), Some(JSONC), None] {
        let f = Fixture::new();
        for path in [JSON, JSONC] {
            f.put(path, if owner == Some(path) { NESTED } else { "{}" });
        }
        for _ in 0..2 {
            f.ok(&["--root", f.root()]);
        }
        let expected = owner.unwrap_or(JSON);
        assert_eq!(f.get(expected).matches("--root").count(), 1);
        assert_eq!(f.get(if expected == JSON { JSONC } else { JSON }), "{}");
    }
}

#[test]
fn preserve_delimiters_in_existing_roots() {
    let f = Fixture::new();
    let prefix = "{\n// preserve é\n\"mcp\":{\"servers\":{\"git-mcp\":{\"type\":\"local\",\"command\":/* before */";
    let suffix = ",/* after */},},},}\n";
    f.put(
        JSONC,
        &format!(r#"{prefix}["/bin/git-mcp","--root","/a,}}","--root","/b, ]",]{suffix}"#),
    );
    f.ok(&["--root", f.root()]);
    let expected = format!(
        r#"{prefix}["/bin/git-mcp", "--root", "/a,}}", "--root", "/b, ]", "--root", {}]{suffix}"#,
        json!(f.root())
    );
    assert_eq!(f.get(JSONC), expected);
}

#[test]
fn interleaved_opencode_arguments_are_normalized() {
    let f = Fixture::new();
    let other = f.directory("other");
    let first = format!("--allow-write={}", f.root());
    let second = format!("--allow-write={other}");
    f.previous(&["--root", f.root(), &first, "--root", &other, &second]);
    f.ok(&["--root", f.root()]);
    assert_eq!(
        f.command(),
        json!([BIN, first, second, "--root", f.root(), "--root", other])
    );
}

#[test]
fn interleaved_opencode_registration_is_idempotent() {
    let f = Fixture::new();
    f.previous(&["--root", f.root(), "--allow-write"]);
    f.ok(&["--root", f.root()]);
    let generated = f.get(JSON);
    f.ok(&["--root", f.root()]);
    assert_eq!(f.get(JSON), generated);
}

#[test]
fn normalizes_inline_roots_and_preserves_write_boundaries() {
    let f = Fixture::new();
    let root = f.directory("a=b");
    let inline = format!("--root={root}");
    let original = f.previous(&[&inline, "--allow-write"]);
    f.error(&["--root", f.root()], "Cannot add roots");
    assert_eq!(f.get(JSON), original);
    f.ok(&["--root", &root]);
    assert_eq!(f.command(), json!([BIN, "--allow-write", "--root", root]));
    let saved = f.get(JSON);
    f.ok(&[&inline]);
    assert_eq!(f.get(JSON), saved);
}

#[test]
fn rejects_invalid_inline_roots_without_rewriting_opencode() {
    let f = Fixture::new();
    for flag in ["--root=", "--root=--allow-write"] {
        let original = f.previous(&[flag]);
        f.error(&["--root", f.root()], "expected a non-empty root path");
        assert_eq!(f.get(JSON), original);
    }
}

#[test]
fn inline_registration_is_stable_across_clients() {
    let f = Fixture::new();
    let root = f.directory("a=b");
    let inline = format!("--root={root}");
    f.put(
        TOML,
        "[mcp_servers.git-mcp]\ncommand = '/bin/git-mcp'\nargs = ['--pre-push-signer=/a=b']\n",
    );
    f.previous(&["--pre-push-signer", "/a=b", &inline]);
    f.ok(&[&inline]);
    let saved = (f.get(TOML), f.get(JSON));
    let doc = saved.0.parse::<toml_edit::DocumentMut>().unwrap();
    let args = doc["mcp_servers"]["git-mcp"]["args"].as_array().unwrap();
    let expected = ["--pre-push-signer", "/a=b", "--root", &root];
    assert!(args.iter().map(|v| v.as_str().unwrap()).eq(expected));
    assert_eq!(
        f.command(),
        json!([BIN, "--pre-push-signer", "/a=b", "--root", root])
    );
    f.ok(&["--root", &root]);
    assert_eq!((f.get(TOML), f.get(JSON)), saved);
}

#[test]
fn rejected_registration_preserves_both_clients() {
    let f = Fixture::new();
    f.ok(&["--root", f.root()]);
    let saved = (f.get(TOML), f.get(JSON));
    for args in [
        vec!["--root="],
        vec!["--pre-push-signer=/key"],
        vec!["--pre-push-signer", "/key"],
    ] {
        f.error(&args, "Unexpected git-mcp");
        assert_eq!((f.get(TOML), f.get(JSON)), saved);
    }
    let other = f.directory("other");
    for flag in [
        "--root=",
        "--root=--bad",
        "--pre-push-signer=",
        "--pre-push-signer=--bad",
    ] {
        let invalid = f.previous(&[flag]);
        f.error(&["--root", &other], "Unexpected git-mcp");
        assert_eq!(f.get(TOML), saved.0);
        assert_eq!(f.get(JSON), invalid);
    }
}

#[test]
fn normalizes_existing_signers_without_adding_trust() {
    let f = Fixture::new();
    f.previous(&[
        "--pre-push-signer=/keys/a=b.pub",
        "--pre-push-signer",
        "/keys/a=b.pub",
    ]);
    f.ok(&["--root", f.root()]);
    assert_eq!(
        f.command(),
        json!([
            BIN,
            "--pre-push-signer",
            "/keys/a=b.pub",
            "--root",
            f.root()
        ])
    );
    let saved = f.get(JSON);
    f.ok(&["--root", f.root()]);
    f.error(&["--pre-push-signer=/keys/new.pub"], "Unexpected git-mcp");
    assert_eq!(f.get(JSON), saved);
}

#[test]
fn rejects_invalid_inline_signers_without_rewriting_opencode() {
    let f = Fixture::new();
    for flag in ["--pre-push-signer=", "--pre-push-signer=--root"] {
        let original = f.previous(&[flag]);
        f.error(&["--root", f.root()], "expected a non-empty signer path");
        assert_eq!(f.get(JSON), original);
    }
}

#[test]
fn interleaved_opencode_rejects_unknown_flag() {
    let f = Fixture::new();
    let original = f.previous(&["--root", f.root(), "--allow-write", "--unknown"]);
    f.error(
        &["--root", f.root()],
        "Argument #4 \"--unknown\": unrecognized argument",
    );
    assert_eq!(f.get(JSON), original);
    f.error(
        &["--bogus"],
        "Argument #1 \"--bogus\": unrecognized argument",
    );
    f.error(&["--root", "--bogus"], "Argument #1 \"--root\": expected");
    f.error(
        &["--allow-write", "--allow-write=/tmp"],
        "Argument #2 \"--allow-write\": cannot combine global and scoped",
    );
}

#[test]
fn interleaved_opencode_requires_all_existing_roots_to_enable_writes() {
    let f = Fixture::new();
    let other = f.directory("other");
    let flag = format!("--allow-write={}", f.root());
    let original = f.previous(&["--root", f.root(), &flag, "--root", &other]);
    f.error(
        &["--allow-write", "--root", f.root()],
        "List every existing root explicitly to enable writes",
    );
    assert_eq!(f.get(JSON), original);
}

#[test]
fn worktree_scope() {
    let f = Fixture::new();
    let _scope = f.directory("worktrees");
    let outside = format!("--allow-write={}", f.home.parent().unwrap().display());
    f.error(
        &[&outside, "--root", f.root()],
        "Write directory must be at or below a configured root",
    );
    let flag = format!("--allow-write={}", f.root());
    f.ok(&[&flag, "--root", f.root()]);
    f.ok(&["--root", f.root()]);
    for path in [TOML, JSON] {
        assert_eq!(f.get(path).matches(&flag).count(), 1);
    }
}

#[test]
fn multiple_worktree_scopes() {
    let f = Fixture::new();
    let first = format!("--allow-write={}", f.directory("first"));
    let second = format!("--allow-write={}", f.directory("second"));
    f.ok(&[&first, &second, "--root", f.root()]);
    f.ok(&["--root", f.root()]);
    for path in [TOML, JSON] {
        for flag in [&first, &second] {
            assert_eq!(f.get(path).matches(flag).count(), 1);
        }
    }
}

#[test]
fn write_scope() {
    let f = Fixture::new();
    let other = f.directory("other");
    f.ok(&["--root", f.root()]);
    f.error(
        &["--allow-write", "--root", &other],
        "List every existing root explicitly to enable writes",
    );
    f.ok(&["--allow-write", "--root", f.root()]);
    f.ok(&["--root", f.root()]);
    f.error(
        &["--root", &other],
        "Cannot add roots to a writable registration without explicit --allow-write",
    );
    for path in [TOML, JSON] {
        assert_eq!(f.get(path).matches("--allow-write").count(), 1);
        assert!(!f.get(path).contains(&other));
    }
}

#[test]
fn invalid_config_reports_file_and_original_line() {
    let f = Fixture::new();
    f.put(
        JSONC,
        "{\n/* comment\non two lines */\n\"a\": 1\n\"b\": 2\n}",
    );
    let error = f.error(&["--root", f.root()], "line 5");
    assert!(error.contains(f.home.join(JSONC).to_str().unwrap()));
    assert!(!f.home.join(TOML).exists());
}

#[test]
fn merge_and_retry() {
    let f = Fixture::new();
    f.put(JSONC, r#"{"mcp":{"servers":{ /* keep */ "other":{},}},}"#);
    f.put(TOML, "model = \"test\"\n");
    let other = f.home.join("opencode");
    for path in [f.root(), other.to_str().unwrap(), other.to_str().unwrap()] {
        f.ok(&["--root", path]);
    }
    let document = f.get(TOML).parse::<toml_edit::DocumentMut>().unwrap();
    assert_eq!(document["model"].as_str(), Some("test"));
    let args = document["mcp_servers"]["git-mcp"]["args"]
        .as_array()
        .unwrap();
    assert_eq!(
        args.iter()
            .filter(|item| item.as_str() == Some("--root"))
            .count(),
        2
    );
    assert_eq!(f.get(JSONC).matches("--root").count(), 2);
    assert!(f.get(JSONC).contains(r#"/* keep */ "other":{}"#));
}

#[test]
fn separate_scope_operand_can_be_interleaved() {
    let f = Fixture::new();
    let scope = f.directory("scope");
    f.previous(&["--allow-write", &scope, "--root", f.root()]);
    f.ok(&["--root", f.root()]);
    assert_eq!(
        f.command(),
        json!([BIN, format!("--allow-write={scope}"), "--root", f.root()])
    );
    f.ok(&["--allow-write", &scope, "--root", f.root()]);
}

#[test]
fn trailing_bare_flag_enables_global_writes() {
    let f = Fixture::new();
    f.previous(&["--root", f.root()]);
    f.ok(&["--root", f.root(), "--allow-write"]);
    assert_eq!(
        f.command(),
        json!([BIN, "--allow-write", "--root", f.root()])
    );
}

#[test]
fn rejects_duplicate_json_keys() {
    let f = Fixture::new();
    f.put(JSON, r#"{"nested":[{"key":1,"\u006bey":2}]}"#);
    f.error(&["--root", f.root()], "Duplicate JSON key");
    f.put(JSONC, "{}");
    f.error(&["--root", f.root()], "Invalid OpenCode configuration");
    assert!(!f.home.join(TOML).exists());
}

#[test]
fn rejects_missing_or_nonlocal_command_and_nonobject() {
    let f = Fixture::new();
    for (text, message) in [
        (
            r#"{"mcp":{"git-mcp":{"type":"local"}}}"#,
            "Missing OpenCode command",
        ),
        (
            r#"{"mcp":{"git-mcp":{"type":"remote","command":[]}}}"#,
            "Expected local OpenCode registration",
        ),
        (
            r#"{"mcp":{"git-mcp":{"type":"local","command":["git-mcp",42]}}}"#,
            "Expected command[1] to be a string",
        ),
        (r#"{"mcp":[]}"#, "Expected a JSON object"),
    ] {
        f.put(JSON, text);
        f.error(&["--root", f.root()], message);
        assert!(!f.home.join(TOML).exists());
    }
}

#[cfg(unix)]
#[test]
fn rejects_symlinked_configuration() {
    let f = Fixture::new();
    let target = f.home.join("unrelated");
    std::os::unix::fs::symlink(&target, f.home.join(JSON)).unwrap();
    f.error(&["--root", f.root()], "Refusing symlinked configuration");
    assert!(!target.exists());
    assert!(!f.home.join(TOML).exists());
}

#[test]
fn selects_flat_or_nested_opencode_layout() {
    let f = Fixture::new();
    f.put(JSON, r#"{"mcp":{}}"#);
    f.ok(&["--root", f.root()]);
    let data: Value = serde_json::from_str(&f.get(JSON)).unwrap();
    assert_eq!(
        data["mcp"]["servers"]["git-mcp"]["command"],
        json!([BIN, "--root", f.root()])
    );
    assert!(data["mcp"].get("git-mcp").is_none());
    f.put(JSON, r#"{"mcp": {"other":{"type":"local"}}}"#);
    f.ok(&["--root", f.root()]);
    assert_eq!(f.command(), json!([BIN, "--root", f.root()]));
    f.put(JSON, r#"{"mcp": {"servers":{},"other":{"type":"local"}}}"#);
    f.ok(&["--root", f.root()]);
    let json: Value = serde_json::from_str(&f.get(JSON)).unwrap();
    assert_eq!(
        json["mcp"]["servers"]["git-mcp"]["command"],
        json!([BIN, "--root", f.root()])
    );
}

#[test]
fn codex_preserves_comments_and_rejects_unsupported_layout() {
    let f = Fixture::new();
    f.put(TOML, "# prefix\n[mcp_servers.git-mcp]\n# command\ncommand = '/bin/git-mcp' # suffix\nargs = []\n");
    f.ok(&["--root", f.root()]);
    let generated = f.get(TOML);
    assert!(generated.contains("# prefix\n[mcp_servers.git-mcp]\n# command\n"));
    assert!(generated.contains(" # suffix\n"));
    f.put(TOML, "[mcp_servers.'git-mcp']\ncommand = '/bin/git-mcp'\n");
    f.error(&["--root", f.root()], "Unsupported Codex table layout");
}
