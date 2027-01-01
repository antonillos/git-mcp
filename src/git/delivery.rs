use super::{Repo, Result, ToolError, snapshot, validate_paths};
use rmcp::schemars::{self, JsonSchema};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::AsyncReadExt,
    process::{ChildStderr, Command},
};

#[cfg(test)]
#[path = "../../tests/unit/delivery_parsing.rs"]
mod parsing_tests;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Paths {
    directory: PathBuf,
    paths: Vec<PathBuf>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Stage {
    directory: PathBuf,
    #[serde(default)]
    paths: Vec<PathBuf>,
    /// Deny by default: explicitly provide literal relative file or directory paths.
    directory_scope: Option<Vec<PathBuf>>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Commit {
    directory: PathBuf,
    message: String,
    /// After staging and comparing the complete staged manifest to reviewed evidence, capture a NEW repo_snapshot with scope all and no paths; pass its token immediately before signing. Scoped review snapshots cannot be used.
    expected_snapshot: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Revision {
    directory: PathBuf,
    commit: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Remote {
    directory: PathBuf,
    /// Exact owner/repo expected in the single origin push URL after SSH host resolution.
    repository: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Push {
    directory: PathBuf,
    /// Exact owner/repo expected in the single origin push URL after SSH host resolution.
    repository: String,
    login: String,
    /// Checked-out local branch containing the reviewed commit. Omit only for detached HEAD.
    branch: Option<String>,
    /// Existing remote branch to update when it differs from the local branch.
    target_branch: Option<String>,
    /// Exact destination tip from the pre-push check; required when HEAD is detached.
    expected_remote_oid: Option<String>,
    commit: String,
    /// Run delivery preflight and report the planned update without invoking git push.
    #[serde(default)]
    dry_run: bool,
    /// Read the exact branch from the push destination after a successful push.
    #[serde(default)]
    verify_remote: bool,
}

fn failed() -> ToolError {
    ToolError::GitError(
        "Delivery operation failed. Inspect local and remote state before retrying.".into(),
    )
}

#[derive(Clone)]
pub struct Scope {
    exact: Vec<PathBuf>,
    subtrees: Vec<PathBuf>,
}

impl Scope {
    pub fn new(roots: &[PathBuf], paths: &[PathBuf]) -> std::result::Result<Self, &'static str> {
        let mut scope = Self {
            exact: Vec::new(),
            subtrees: Vec::new(),
        };
        for path in paths {
            if path == Path::new("__exact_roots__") {
                scope.exact = roots.to_vec();
                continue;
            }
            if !path.is_absolute() {
                return Err("Expected an absolute write directory");
            }
            let dir = path.canonicalize().map_err(|_| "Invalid write directory")?;
            if !dir.is_dir() || !roots.iter().any(|root| dir.starts_with(root)) {
                return Err("Write directory must be at or below a configured root");
            }
            scope.subtrees.push(dir);
        }
        Ok(scope)
    }
}

async fn checkout(scope: &Scope, directory: &Path) -> Result<Repo> {
    let mut roots = scope.exact.clone();
    roots.extend(scope.subtrees.iter().cloned());
    let repo = Repo::open(&roots, directory).await.map_err(|error| match error {
        ToolError::RootNotAllowed(_) => ToolError::RootNotAllowed("Delivery requires an exact write root or a checkout within an authorized write subtree"),
        other => other,
    })?;
    if !scope.exact.contains(&repo.0) && !scope.subtrees.iter().any(|path| repo.0.starts_with(path))
    {
        return Err(ToolError::RootNotAllowed(
            "Delivery requires an exact write root or a checkout within an authorized write subtree",
        ));
    }
    Ok(repo)
}

// Use the user's signing configuration and hooks, never caller-supplied Git overrides.
fn command(repo: &Repo, program: &str) -> Command {
    let mut cmd = Command::new(program);
    cmd.current_dir(&repo.0)
        .env_clear()
        .env("LC_ALL", "C")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    for key in [
        "PATH",
        "HOME",
        "XDG_CONFIG_HOME",
        "SSH_AUTH_SOCK",
        "GNUPGHOME",
        "GPG_TTY",
    ] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    cmd
}

fn git(repo: &Repo) -> Command {
    let mut cmd = command(repo, "git");
    cmd.args(["--no-pager", "--literal-pathspecs"]);
    cmd
}

const STAGE_TIMEOUT: &str =
    "Git staging timed out; inspect the index with repo_diff mode staged before retrying";

async fn run(cmd: &mut Command, timeout_message: &'static str) -> Result<()> {
    let status = tokio::time::timeout(Duration::from_secs(60), cmd.status())
        .await
        .map_err(|_| ToolError::Timeout(timeout_message))?
        .map_err(|_| failed())?;
    if !status.success() {
        return Err(failed());
    }
    Ok(())
}

pub async fn stage(roots: &Scope, input: Stage) -> Result<Value> {
    match input.directory_scope {
        None => {
            change_index(
                roots,
                Paths {
                    directory: input.directory,
                    paths: input.paths,
                },
                &["add", "--"],
                STAGE_TIMEOUT,
            )
            .await
        }
        Some(dirs) if input.paths.is_empty() => {
            stage_directories(roots, &input.directory, &dirs).await
        }
        Some(_) => Err(ToolError::InvalidParams(
            "Specify paths or directory_scope, not both",
        )),
    }
}

async fn stage_directories(roots: &Scope, directory: &Path, dirs: &[PathBuf]) -> Result<Value> {
    validate_paths(dirs)?;
    let repo = checkout(roots, directory).await?;
    if !dirs.is_empty() {
        stage_modified(&repo, dirs).await?;
    }
    Ok(json!({"ok":true}))
}

async fn stage_modified(repo: &Repo, dirs: &[PathBuf]) -> Result<()> {
    let (bytes, truncated) = repo
        .run(&["ls-files", "-m", "-z", "--"], dirs, super::LIMIT)
        .await?;
    if truncated {
        return Err(ToolError::InvalidParams(
            "Modified file list exceeds the staging limit",
        ));
    }
    let paths = std::str::from_utf8(&bytes)
        .map_err(|_| ToolError::InvalidParams("Directory staging requires UTF-8 paths"))?;
    if !paths.is_empty() {
        run(
            git(repo)
                .args(["add", "-u", "--"])
                .args(paths.split_terminator('\0')),
            STAGE_TIMEOUT,
        )
        .await?;
    }
    Ok(())
}

pub async fn unstage(roots: &Scope, input: Paths) -> Result<Value> {
    change_index(
        roots,
        input,
        &["reset", "-q", "--"],
        "Git unstaging timed out; inspect the index with repo_diff mode staged before retrying",
    )
    .await
}

async fn change_index(
    roots: &Scope,
    input: Paths,
    args: &[&str],
    timeout_message: &'static str,
) -> Result<Value> {
    validate_paths(&input.paths)?;
    if input.paths.is_empty() {
        return Err(ToolError::InvalidParams("Specify literal paths"));
    }
    let repo = checkout(roots, &input.directory).await?;
    run(git(&repo).args(args).args(input.paths), timeout_message).await?;
    Ok(json!({"ok":true}))
}

async fn head(repo: &Repo) -> Result<String> {
    Ok(repo
        .read(&["rev-parse", "--verify", "HEAD"])
        .await?
        .trim()
        .to_owned())
}

async fn verify(repo: &Repo, oid: &str) -> Result<()> {
    if !matches!(oid.len(), 40 | 64) || !oid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(ToolError::InvalidParams("Expected a full commit ID"));
    }
    run(
        git(repo)
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .args(["verify-commit", "--", oid]),
        "Git signature verification timed out; check the signing verifier before retrying",
    )
    .await
}

pub async fn verify_commit(roots: &Scope, input: Revision) -> Result<Value> {
    let repo = checkout(roots, &input.directory).await?;
    verify(&repo, &input.commit).await?;
    Ok(json!({"commit":input.commit,"verified":true}))
}

fn valid_message(message: &str) -> bool {
    !message.trim().is_empty() && message.len() <= 8192 && !message.contains('\0')
}

pub async fn commit(roots: &Scope, input: Commit) -> Result<Value> {
    if !valid_message(&input.message) {
        return Err(ToolError::InvalidParams(
            "Expected a non-empty message up to 8192 bytes",
        ));
    }
    let repo = checkout(roots, &input.directory).await?;
    if let Some(expected) = &input.expected_snapshot {
        snapshot::require(&repo, expected).await?;
    }
    run(
        git(&repo).args(["commit", "--quiet", "--gpg-sign", "-m", &input.message]),
        "Signed Git commit timed out; inspect HEAD and the index before retrying",
    )
    .await?;
    verified_head(&repo).await
}

async fn verified_head(repo: &Repo) -> Result<Value> {
    let oid = head(repo).await?;
    verify(repo, &oid).await.map_err(|_| {
        ToolError::GitError(
            "Commit created but signature verification failed. Inspect HEAD before retrying."
                .into(),
        )
    })?;
    Ok(json!({"commit":oid,"verified":true}))
}

pub(super) fn validate_repository(repository: &str) -> Result<()> {
    let (owner, name) = repository
        .split_once('/')
        .ok_or(ToolError::InvalidParams("Expected owner/repo"))?;
    if ![owner, name].into_iter().all(valid_component) {
        return Err(ToolError::InvalidParams("Invalid GitHub repository"));
    }
    Ok(())
}

async fn destination(repo: &Repo, repository: &str) -> Result<(String, String)> {
    validate_repository(repository)?;
    let (success, urls) =
        capture(git(repo).args(["remote", "get-url", "--push", "--all", "origin"])).await?;
    let url = single_origin(success, &urls)?;
    let (host, path) = ssh_origin(url).ok_or(ToolError::InvalidParams(
        "Origin push URLs: 1; excluded non-SSH or unrecognized SSH shape: 1; host not resolved",
    ))?;
    let shape = check_host(repo, host).await?;
    if path.strip_suffix(".git") != Some(repository) {
        return Err(ToolError::InvalidDestination(format!(
            "Origin push URLs: 1; {shape} resolves to GitHub; excluded repository mismatch: 1"
        )));
    }
    Ok((host.to_owned(), url.to_owned()))
}

async fn capture(cmd: &mut Command) -> Result<(bool, String)> {
    let mut child = cmd.stdout(Stdio::piped()).spawn().map_err(|_| failed())?;
    let bytes = super::read_stdout(&mut child, super::LIMIT).await?;
    if bytes.len() > super::LIMIT {
        return Err(ToolError::InternalError(
            "Delivery metadata exceeds output limit",
        ));
    }
    let success = child.wait().await.map_err(|_| failed())?.success();
    let text = String::from_utf8(bytes)
        .map_err(|_| ToolError::InternalError("Invalid delivery metadata encoding"))?;
    Ok((success, text))
}

fn single_origin(success: bool, urls: &str) -> Result<&str> {
    let count = urls.lines().count();
    match (success, count) {
        (true, 1) => Ok(urls.trim_end_matches('\n')),
        (_, 0) => Err(ToolError::InvalidParams(
            "Origin push URLs: 0; no URL shape or resolved host",
        )),
        (true, _) => Err(ToolError::InvalidDestination(format!(
            "Origin push URLs: {count}; multiple push URLs excluded; host shapes not evaluated"
        ))),
        (false, _) => Err(ToolError::InternalError(
            "Could not read origin push URLs; host shapes not evaluated",
        )),
    }
}

fn ssh_origin(url: &str) -> Option<(&str, &str)> {
    let (host, path) = match url.strip_prefix("ssh://git@") {
        Some(url) => url.split_once('/')?,
        None => url.strip_prefix("git@")?.split_once(':')?,
    };
    valid_host(host).then_some((host, path))
}

fn valid_host(host: &str) -> bool {
    host.starts_with(|c: char| c.is_ascii_alphanumeric())
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
}

fn effective_host(config: &str) -> Option<&str> {
    config
        .lines()
        .find_map(|line| line.strip_prefix("hostname "))
        .filter(|host| valid_host(host))
}

fn host_shape(host: &str) -> &'static str {
    if host.eq_ignore_ascii_case("github.com") {
        "literal GitHub SSH URL"
    } else {
        "SSH alias URL"
    }
}

async fn check_host(repo: &Repo, host: &str) -> Result<&'static str> {
    let shape = host_shape(host);
    let error = || {
        ToolError::InternalError("Origin push URLs: 1; could not read ssh -G hostname for SSH URL")
    };
    let (success, config) = capture(
        command(repo, "ssh")
            .args(SSH.split_whitespace().skip(1))
            .args(["-G", "-l", "git", "--", host]),
    )
    .await
    .map_err(|_| error())?;
    let resolved = success
        .then(|| effective_host(&config))
        .flatten()
        .ok_or_else(error)?;
    if !resolved.eq_ignore_ascii_case("github.com") {
        return Err(ToolError::InvalidDestination(format!(
            "Origin push URLs: 1; {shape}; excluded resolved non-GitHub host: 1"
        )));
    }
    Ok(shape)
}

fn valid_component(s: &str) -> bool {
    (1..=100).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        && !matches!(s, "." | "..")
}

const SSH: &str = "ssh -oBatchMode=yes -oStrictHostKeyChecking=yes";
const IDENTITY_GREETING_LIMIT: usize = 1024;

async fn read_identity_greeting(stderr: ChildStderr) -> Result<String> {
    let mut greeting = String::new();
    let bytes_read = stderr
        .take((IDENTITY_GREETING_LIMIT + 1) as u64)
        .read_to_string(&mut greeting)
        .await
        .map_err(|_| failed())?;
    if bytes_read > IDENTITY_GREETING_LIMIT {
        return Err(failed());
    }
    Ok(greeting)
}

async fn identity(repo: &Repo, host: &str) -> Result<String> {
    let mut ssh = command(repo, "ssh");
    let mut child = ssh
        .args(SSH.split_whitespace().skip(1))
        .args(["-T", "-l", "git", "--", host])
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| failed())?;
    let greeting = read_identity_greeting(child.stderr.take().ok_or_else(failed)?).await?;
    let login = greeting
        .trim()
        .strip_prefix("Hi ")
        .and_then(|s| {
            s.strip_suffix(
                "! You've successfully authenticated, but GitHub does not provide shell access.",
            )
        })
        .filter(|s| valid_component(s))
        .ok_or_else(failed)?;
    if child.wait().await.map_err(|_| failed())?.code() != Some(1) {
        return Err(failed());
    }
    Ok(login.to_owned())
}

async fn preflight(repo: &Repo, repository: &str) -> Result<(String, String)> {
    tokio::time::timeout(Duration::from_secs(15), async {
        let (host, url) = destination(repo, repository).await?;
        Ok((identity(repo, &host).await?, url))
    })
    .await
    .map_err(|_| ToolError::Timeout("Git remote verification timed out; check SSH connectivity and identity before retrying"))?
}

pub async fn remote_info(roots: &Scope, input: Remote) -> Result<Value> {
    let repo = checkout(roots, &input.directory).await?;
    let (login, _) = preflight(&repo, &input.repository).await?;
    Ok(json!({"remote":"origin","repository":input.repository,"login":login}))
}

async fn verify_target(repo: &Repo, input: &Push) -> Result<()> {
    let branch = snapshot::optional_metadata(repo, &["symbolic-ref", "-q", "HEAD"]).await?;
    let expected = input
        .branch
        .as_deref()
        .map(super::pre_push::branch_ref)
        .transpose()?;
    let expected = expected.map_or_else(Vec::new, |name| format!("{name}\n").into_bytes());
    if branch != expected || head(repo).await? != input.commit {
        return Err(ToolError::InvalidParams(
            "Expected current branch or detached state and exact HEAD",
        ));
    }
    Ok(())
}

fn target_branch(input: &Push) -> Result<&str> {
    input
        .target_branch
        .as_deref()
        .or(input.branch.as_deref())
        .ok_or(ToolError::InvalidParams(
            "Detached HEAD requires an explicit target_branch",
        ))
}

pub async fn push(roots: &Scope, input: Push) -> Result<Value> {
    let repo = checkout(roots, &input.directory).await?;
    let (target, reference) = checked_push_ref(&repo, &input).await?;
    let url = push_destination(&repo, &input).await?;
    let expected_oid = target_tip(&repo, &input, &url, target, &reference).await?;
    let plan = json!({"branch":target,"expected_remote_oid":expected_oid,"action":"push"});
    let mut result = json!({"commit":input.commit,"branch":input.branch,"remote":"origin","dry_run":input.dry_run,"preflight":plan});
    if input.dry_run {
        return Ok(result);
    }
    send_and_confirm(
        &repo,
        &input,
        &url,
        &reference,
        expected_oid.as_deref(),
        &mut result,
    )
    .await?;
    Ok(result)
}

async fn checked_push_ref<'a>(repo: &Repo, input: &'a Push) -> Result<(&'a str, String)> {
    verify_target(repo, input).await?;
    verify(repo, &input.commit).await?;
    let target = target_branch(input)?;
    require_remote_expectation(input)?;
    Ok((target, super::pre_push::branch_ref(target)?))
}

fn require_remote_expectation(input: &Push) -> Result<()> {
    if input.branch.is_none() && input.expected_remote_oid.is_none() {
        return Err(ToolError::InvalidParams(
            "Detached HEAD requires expected_remote_oid from the pre-push check",
        ));
    }
    Ok(())
}

async fn target_tip(
    repo: &Repo,
    input: &Push,
    url: &str,
    target: &str,
    reference: &str,
) -> Result<Option<String>> {
    if Some(target) == input.branch.as_deref() && input.expected_remote_oid.is_none() {
        return Ok(None);
    }
    let oid = remote_oid(repo, url, reference)
        .await?
        .ok_or(ToolError::InvalidParams(
            "The target branch must already exist on origin",
        ))?;
    check_expected_remote(input.expected_remote_oid.as_deref(), &oid)?;
    require_fast_forward(repo, &oid, &input.commit).await?;
    Ok(Some(oid))
}

fn check_expected_remote(expected: Option<&str>, oid: &str) -> Result<()> {
    if expected.is_some_and(|expected| expected != oid) {
        return Err(ToolError::InvalidParams(
            "The live destination tip differs from expected_remote_oid",
        ));
    }
    Ok(())
}

async fn require_fast_forward(repo: &Repo, remote: &str, commit: &str) -> Result<()> {
    let mut cmd = git(repo);
    let (success, _) = tokio::time::timeout(
        Duration::from_secs(15),
        capture(
            cmd.env("GIT_NO_REPLACE_OBJECTS", "1")
                .env("GIT_GRAFT_FILE", null_device())
                .args(["merge-base", "--is-ancestor", remote, commit]),
        ),
    )
    .await
    .map_err(|_| ToolError::Timeout("Checking target ancestry timed out"))??;
    if !success {
        return Err(ToolError::InvalidParams(
            "The target tip must be available locally and be an ancestor of the reviewed commit",
        ));
    }
    Ok(())
}

fn null_device() -> &'static str {
    if cfg!(windows) { "NUL" } else { "/dev/null" }
}

async fn push_destination(repo: &Repo, input: &Push) -> Result<String> {
    let (login, url) = preflight(repo, &input.repository).await?;
    if login != input.login {
        return Err(ToolError::InvalidParams("Unexpected SSH identity"));
    }
    Ok(url)
}

async fn send_and_confirm(
    repo: &Repo,
    input: &Push,
    url: &str,
    reference: &str,
    expected_oid: Option<&str>,
    result: &mut Value,
) -> Result<()> {
    verify_target(repo, input).await?;
    require_same_destination(repo, url).await?;
    push_ref(repo, &input.commit, reference, expected_oid).await?;
    if input.verify_remote {
        confirm_push(repo, &input.commit, url, reference).await?;
        result["remote_verified"] = json!(true);
    }
    Ok(())
}

async fn require_same_destination(repo: &Repo, url: &str) -> Result<()> {
    let (success, urls) =
        capture(git(repo).args(["remote", "get-url", "--push", "--all", "origin"])).await?;
    if single_origin(success, &urls)? != url {
        return Err(ToolError::InvalidParams(
            "Origin changed during push preflight",
        ));
    }
    Ok(())
}

async fn confirm_push(repo: &Repo, commit: &str, url: &str, reference: &str) -> Result<()> {
    if matches!(remote_oid(repo, url, reference).await, Ok(Some(oid)) if oid == commit) {
        return Ok(());
    }
    Err(ToolError::GitError(
        "Push completed, but the exact remote branch could not be confirmed. Inspect remote state before retrying."
            .into(),
    ))
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LsRemote {
    directory: PathBuf,
    repository: String,
    login: String,
    reference: String,
}

pub async fn ls_remote(scope: &Scope, input: LsRemote) -> Result<Value> {
    let repo = checkout(scope, &input.directory).await?;
    let reference = &input.reference;
    validate_remote_ref(&repo, reference).await?;
    let (login, url) = preflight(&repo, &input.repository).await?;
    if login != input.login {
        return Err(ToolError::InvalidParams("Unexpected SSH identity"));
    }
    let oid = remote_oid(&repo, &url, reference).await?;
    Ok(json!({"remote":"origin","reference":reference,"oid":oid}))
}

async fn validate_remote_ref(repo: &Repo, reference: &str) -> Result<()> {
    if !reference.starts_with("refs/heads/") && !reference.starts_with("refs/tags/") {
        return Err(ToolError::InvalidParams(
            "Expected a full branch or tag ref",
        ));
    }
    repo.read(&["check-ref-format", reference]).await?;
    Ok(())
}

async fn remote_oid(repo: &Repo, url: &str, reference: &str) -> Result<Option<String>> {
    tokio::time::timeout(
        Duration::from_secs(15),
        read_remote_oid(repo, url, reference),
    )
    .await
    .map_err(|_| {
        ToolError::Timeout("Git remote ref query timed out; check SSH connectivity before retrying")
    })?
}

async fn read_remote_oid(repo: &Repo, url: &str, reference: &str) -> Result<Option<String>> {
    let mut cmd = git(repo);
    cmd.env("GIT_SSH_COMMAND", SSH)
        .env("GIT_SSH_VARIANT", "ssh")
        .args([
            "-c",
            "protocol.allow=never",
            "-c",
            "protocol.ssh.allow=always",
        ]);
    let (success, expanded) =
        capture(git(repo).args(["ls-remote", "--get-url", "--", url])).await?;
    if !success || expanded.strip_suffix('\n') != Some(url) {
        return Err(failed());
    }
    let (success, output) =
        capture(cmd.args(["ls-remote", "--refs", "--", url, reference])).await?;
    if !success {
        return Err(failed());
    }
    parse_remote_oid(&output, reference)
}

fn parse_remote_oid(output: &str, reference: &str) -> Result<Option<String>> {
    if output.is_empty() {
        return Ok(None);
    }
    let oid = output
        .strip_suffix(&format!("\t{reference}\n"))
        .ok_or_else(failed)?;
    if !matches!(oid.len(), 40 | 64) || !oid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(failed());
    }
    Ok(Some(oid.to_owned()))
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorktreeAdd {
    directory: PathBuf,
    path: PathBuf,
    commit: String,
    new_branch: Option<String>,
}

fn worktree_path(scope: &Scope, path: &Path) -> Result<PathBuf> {
    let invalid = || ToolError::InvalidParams("Expected a new absolute worktree path");
    let name = path.file_name().ok_or_else(invalid)?;
    let parent = path
        .parent()
        .ok_or_else(invalid)?
        .canonicalize()
        .map_err(|_| invalid())?;
    let target = parent.join(name);
    if target.as_os_str() != path.as_os_str() || target.symlink_metadata().is_ok() {
        return Err(invalid());
    }
    if !scope.subtrees.iter().any(|root| parent.starts_with(root)) {
        return Err(ToolError::RootNotAllowed(
            "Expected a writable destination subtree",
        ));
    }
    if target.iter().any(|part| part.eq_ignore_ascii_case(".git")) {
        return Err(invalid());
    }
    Ok(target)
}

pub async fn worktree_add(scope: &Scope, input: WorktreeAdd) -> Result<Value> {
    let repo = checkout(scope, &input.directory).await?;
    let path = worktree_path(scope, &input.path)?;
    if repo.resolve(&input.commit).await? != input.commit {
        return Err(ToolError::InvalidParams("Expected a full local commit ID"));
    }
    let mut cmd = repo.command(&["worktree", "add"]);
    worktree_branch(&repo, &mut cmd, input.new_branch.as_deref()).await?;
    run(
        cmd.arg("--").arg(&path).arg(&input.commit).stdout(Stdio::null()),
        "Git worktree creation timed out; inspect repo_worktrees, the destination and branch state before retrying",
    )
    .await?;
    Ok(
        json!({"path":path,"head":input.commit,"branch":input.new_branch,"detached":input.new_branch.is_none()}),
    )
}

async fn worktree_branch(repo: &Repo, cmd: &mut Command, branch: Option<&str>) -> Result<()> {
    if let Some(branch) = branch {
        if branch.starts_with('-') {
            return Err(ToolError::InvalidParams("Invalid branch"));
        }
        repo.read(&["check-ref-format", &format!("refs/heads/{branch}")])
            .await?;
        cmd.args(["-b", branch]);
    } else {
        cmd.arg("--detach");
    }
    Ok(())
}

async fn push_ref(
    repo: &Repo,
    commit: &str,
    reference: &str,
    expected_oid: Option<&str>,
) -> Result<()> {
    let spec = format!("{commit}:{reference}");
    let mut cmd = git(repo);
    cmd.env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_GRAFT_FILE", null_device())
        .env("GIT_SSH_COMMAND", SSH)
        .env("GIT_SSH_VARIANT", "ssh")
        .args([
            "-c",
            "remote.origin.mirror=false",
            "-c",
            "protocol.allow=never",
            "-c",
            "protocol.ssh.allow=always",
            "push",
            "--no-follow-tags",
            "--recurse-submodules=no",
        ]);
    // The independently proven fast-forward may proceed only from this exact live tip.
    if let Some(oid) = expected_oid {
        cmd.arg(format!("--force-with-lease={reference}:{oid}"));
    }
    run(
        cmd.args(["origin", &spec]),
        "Git push timed out; query the remote branch with git_ls_remote before retrying",
    )
    .await
}
