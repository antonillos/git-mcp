use super::{Repo, Result, ToolError, validate_paths};
use rmcp::schemars::{self, JsonSchema};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{io::AsyncReadExt, process::Command};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Paths {
    directory: PathBuf,
    paths: Vec<PathBuf>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Commit {
    directory: PathBuf,
    message: String,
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
    repository: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Push {
    directory: PathBuf,
    repository: String,
    login: String,
    branch: String,
    commit: String,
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
            if !dir.is_dir()
                || !roots
                    .iter()
                    .any(|root| dir != *root && dir.starts_with(root))
            {
                return Err("Write directory must be strictly inside a configured root");
            }
            scope.subtrees.push(dir);
        }
        Ok(scope)
    }
}

async fn checkout(scope: &Scope, directory: &Path) -> Result<Repo> {
    let mut roots = scope.exact.clone();
    roots.extend(scope.subtrees.iter().cloned());
    let repo = Repo::open(&roots, directory).await?;
    if !scope.exact.contains(&repo.0) && !scope.subtrees.iter().any(|path| repo.0.starts_with(path))
    {
        return Err(ToolError::RootNotAllowed(
            "Delivery requires an authorized checkout",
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

async fn run(cmd: &mut Command) -> Result<()> {
    let status = tokio::time::timeout(Duration::from_secs(60), cmd.status())
        .await
        .map_err(|_| ToolError::Timeout("Check operation state before retrying"))?
        .map_err(|_| failed())?;
    if !status.success() {
        return Err(failed());
    }
    Ok(())
}

pub async fn stage(roots: &Scope, input: Paths) -> Result<Value> {
    change_index(roots, input, &["add", "--"]).await
}

pub async fn unstage(roots: &Scope, input: Paths) -> Result<Value> {
    change_index(roots, input, &["reset", "-q", "--"]).await
}

async fn change_index(roots: &Scope, input: Paths, args: &[&str]) -> Result<Value> {
    validate_paths(&input.paths)?;
    if input.paths.is_empty() {
        return Err(ToolError::InvalidParams("Specify literal paths"));
    }
    let repo = checkout(roots, &input.directory).await?;
    run(git(&repo).args(args).args(input.paths)).await?;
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
    run(git(repo).args(["verify-commit", "--", oid])).await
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
    run(git(&repo).args(["commit", "--quiet", "--gpg-sign", "-m", &input.message])).await?;
    let oid = head(&repo).await?;
    verify(&repo, &oid).await.map_err(|_| {
        ToolError::GitError(
            "Commit created but signature verification failed. Inspect HEAD before retrying."
                .into(),
        )
    })?;
    Ok(json!({"commit":oid,"verified":true}))
}

fn validate_repository(repository: &str) -> Result<()> {
    let (owner, name) = repository
        .split_once('/')
        .ok_or(ToolError::InvalidParams("Expected owner/repo"))?;
    if ![owner, name].into_iter().all(valid_component) {
        return Err(ToolError::InvalidParams("Invalid GitHub repository"));
    }
    Ok(())
}

async fn destination(repo: &Repo, repository: &str) -> Result<()> {
    validate_repository(repository)?;
    let mut cmd = git(repo);
    cmd.args(["remote", "get-url", "--push", "--all", "origin"])
        .stdout(Stdio::piped());
    let mut child = cmd.spawn().map_err(|_| failed())?;
    let bytes = super::read_stdout(&mut child, 1024).await?;
    if bytes != format!("git@github.com:{repository}.git\n").as_bytes() {
        return Err(ToolError::InvalidParams(
            "Expected exactly one matching GitHub SSH origin",
        ));
    }
    if !child.wait().await.map_err(|_| failed())?.success() {
        return Err(failed());
    }
    Ok(())
}

fn valid_component(s: &str) -> bool {
    (1..=100).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        && !matches!(s, "." | "..")
}

const SSH: &str = "ssh -oBatchMode=yes -oStrictHostKeyChecking=yes";

async fn identity(repo: &Repo) -> Result<String> {
    let mut ssh = command(repo, "ssh");
    let mut child = ssh
        .args(SSH.split_whitespace().skip(1))
        .args(["-T", "git@github.com"])
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| failed())?;
    let mut greeting = String::new();
    child
        .stderr
        .take()
        .ok_or_else(failed)?
        .take(1024)
        .read_to_string(&mut greeting)
        .await
        .map_err(|_| failed())?;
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

async fn preflight(repo: &Repo, repository: &str) -> Result<String> {
    tokio::time::timeout(Duration::from_secs(15), async {
        destination(repo, repository).await?;
        identity(repo).await
    })
    .await
    .map_err(|_| ToolError::Timeout("Remote verification timed out"))?
}

pub async fn remote_info(roots: &Scope, input: Remote) -> Result<Value> {
    let repo = checkout(roots, &input.directory).await?;
    let login = preflight(&repo, &input.repository).await?;
    Ok(json!({"remote":"origin","repository":input.repository,"login":login}))
}

async fn verify_target(repo: &Repo, input: &Push) -> Result<()> {
    let branch = repo.read(&["symbolic-ref", "HEAD"]).await?;
    if branch != format!("refs/heads/{}\n", input.branch) || head(repo).await? != input.commit {
        return Err(ToolError::InvalidParams("Expected current branch and HEAD"));
    }
    verify(repo, &input.commit).await
}

pub async fn push(roots: &Scope, input: Push) -> Result<Value> {
    let repo = checkout(roots, &input.directory).await?;
    verify_target(&repo, &input).await?;
    if preflight(&repo, &input.repository).await? != input.login {
        return Err(ToolError::InvalidParams("Unexpected SSH identity"));
    }
    let spec = format!("{}:refs/heads/{}", input.commit, input.branch);
    run(git(&repo)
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
            "origin",
            &spec,
        ]))
    .await?;
    Ok(json!({"commit":input.commit,"branch":input.branch,"remote":"origin"}))
}
