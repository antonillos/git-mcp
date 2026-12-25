pub mod delivery;
pub mod pre_push;
pub mod sync;

use rmcp::schemars::{self, JsonSchema};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    path::{Component, Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{io::AsyncReadExt, process::Command};

#[derive(Debug, serde::Serialize)]
#[serde(tag = "code", content = "message", rename_all = "snake_case")]
pub enum ToolError {
    InvalidParams(&'static str),
    #[serde(rename = "invalid_params")]
    InvalidLimit(String),
    #[serde(rename = "invalid_params")]
    InvalidDestination(String),
    InvalidCheckout(&'static str),
    RootNotAllowed(&'static str),
    GitError(String),
    Timeout(&'static str),
    InternalError(&'static str),
}

type Result<T> = std::result::Result<T, ToolError>;
const LIMIT: usize = 65536;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Inspect {
    directory: PathBuf,
    base: Option<String>,
    #[serde(default)]
    summary: bool,
}

#[derive(Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Mode {
    #[default]
    Unstaged,
    Staged,
    Base,
}

#[derive(Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Format {
    #[default]
    Stat,
    Patch,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(extend(
    "if" = {"required":["mode"],"properties":{"mode":{"const":"base"}}},
    "then" = {"required":["base"],"properties":{"base":{"type":"string","minLength":1}}},
    "else" = {"properties":{"base":{"type":"null"}}}
))]
pub struct Diff {
    directory: PathBuf,
    #[serde(default)]
    mode: Mode,
    /// Required for base mode. Omit for staged and unstaged comparisons.
    base: Option<String>,
    #[serde(default)]
    format: Format,
    #[serde(default)]
    paths: Vec<PathBuf>,
    max_bytes: Option<usize>,
    /// Byte offset returned as next_offset by a previous patch response; non-UTF-8 patches are rejected.
    offset_bytes: Option<usize>,
}

#[derive(Default, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum CheckMode {
    #[default]
    Unstaged,
    Staged,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Check {
    directory: PathBuf,
    #[serde(default)]
    mode: CheckMode,
    #[serde(default)]
    paths: Vec<PathBuf>,
    max_bytes: Option<usize>,
}

pub async fn check(roots: &[PathBuf], input: Check) -> Result<Value> {
    let limit = output_limit(input.max_bytes, &input.paths, false)?;
    let repo = Repo::open(roots, &input.directory).await?;
    let mut args = FLAGS.to_vec();
    if matches!(input.mode, CheckMode::Staged) {
        args.push("--cached");
    }
    args.extend(["--check", "--"]);
    let (bytes, truncated) = repo.run(&args, &input.paths, limit).await?;
    let output = String::from_utf8_lossy(&bytes);
    let mut diagnostics = Vec::new();
    let mut lines = output.split_inclusive('\n');
    while let Some(header) = lines.next() {
        let Some(header) = header.strip_suffix('\n') else {
            break;
        };
        let diagnostic = parse_diagnostic(header)?;
        // Only inline whitespace errors include an echoed source line.
        if !matches!(
            diagnostic["message"].as_str(),
            Some("leftover conflict marker" | "new blank line at EOF.")
        ) {
            lines.next();
        }
        diagnostics.push(diagnostic);
    }
    Ok(json!({"clean":bytes.is_empty(),"diagnostics":diagnostics,"truncated":truncated}))
}

fn parse_diagnostic(header: &str) -> Result<Value> {
    let invalid = || ToolError::InternalError("Unexpected Git check output");
    let (location, message) = header.rsplit_once(": ").ok_or_else(invalid)?;
    let (path, number) = location.rsplit_once(':').ok_or_else(invalid)?;
    let line = number.parse::<usize>().map_err(|_| invalid())?;
    Ok(json!({"path":path,"line":line,"message":message}))
}

fn checkout_path(roots: &[PathBuf], directory: &Path) -> Result<PathBuf> {
    if !directory.is_absolute() {
        return Err(ToolError::InvalidParams("Use an absolute directory"));
    }
    let path = directory
        .canonicalize()
        .map_err(|_| ToolError::InvalidCheckout("Invalid directory"))?;
    if !roots.iter().any(|root| path.starts_with(root)) {
        return Err(ToolError::RootNotAllowed("request repo_root_plan"));
    }
    if !path.join(".git").exists() {
        return Err(ToolError::InvalidCheckout("Expected checkout root"));
    }
    Ok(path)
}

struct Repo(PathBuf);

impl Repo {
    async fn open(roots: &[PathBuf], directory: &Path) -> Result<Self> {
        let repo = Self(checkout_path(roots, directory)?);
        let top = repo.read(&["rev-parse", "--show-toplevel"]).await?;
        if top.strip_suffix('\n').map(Path::new) != Some(repo.0.as_path()) {
            return Err(ToolError::InvalidCheckout("Checkout mismatch"));
        }
        Ok(repo)
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new("git");
        cmd.current_dir(&self.0)
            .env_clear()
            .env(
                "PATH",
                std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into()),
            )
            .env(
                "HOME",
                std::env::var_os("HOME").unwrap_or_else(|| "/".into()),
            )
            .env("LC_ALL", "C")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .args([
                "--no-pager",
                "--no-optional-locks",
                "--literal-pathspecs",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "protocol.allow=never",
            ])
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .kill_on_drop(true);
        cmd
    }

    async fn run(&self, args: &[&str], paths: &[PathBuf], limit: usize) -> Result<(Vec<u8>, bool)> {
        tokio::time::timeout(Duration::from_secs(15), async {
            let mut child = self.command(args).args(paths).spawn().map_err(|e| {
                ToolError::GitError(format!("Could not start Git ({:?})", e.kind()))
            })?;
            let mut bytes = read_stdout(&mut child, limit).await?;
            if bytes.len() > limit {
                bytes.truncate(limit);
                let _ = child.kill().await;
                return Ok((bytes, true));
            }
            let status = child
                .wait()
                .await
                .map_err(|_| ToolError::GitError("Could not wait for Git".into()))?;
            validate_exit(args, status, &bytes)?;
            Ok((bytes, false))
        })
        .await
        .map_err(|_| ToolError::Timeout("Git timed out"))?
    }

    async fn page(
        &self,
        args: &[&str],
        paths: &[PathBuf],
        offset: usize,
        limit: usize,
    ) -> Result<(Vec<u8>, bool)> {
        tokio::time::timeout(Duration::from_secs(15), async {
            let mut child = self.command(args).args(paths).spawn().map_err(|e| {
                ToolError::GitError(format!("Could not start Git ({:?})", e.kind()))
            })?;
            let bytes = read_page(&mut child, offset, limit).await?;
            finish_page(&mut child, args, bytes, limit).await
        })
        .await
        .map_err(|_| ToolError::Timeout("Git timed out"))?
    }

    async fn read(&self, args: &[&str]) -> Result<String> {
        let (bytes, truncated) = self.run(args, &[], 4194304).await?;
        if truncated {
            return Err(ToolError::InternalError("Metadata exceeds 4 MiB"));
        }
        String::from_utf8(bytes).map_err(|_| ToolError::InternalError("Expected UTF-8 metadata"))
    }

    async fn resolve(&self, name: &str) -> Result<String> {
        if name.is_empty()
            || name.len() > 256
            || name.starts_with('-')
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._/-".contains(&b))
        {
            return Err(ToolError::InvalidParams("Expected a commit ID or ref name"));
        }
        let oid = self
            .read(&[
                "rev-parse",
                "--verify",
                "--end-of-options",
                &format!("{name}^{{commit}}"),
            ])
            .await?;
        Ok(oid.trim().to_owned())
    }
}

async fn finish_page(
    child: &mut tokio::process::Child,
    args: &[&str],
    mut bytes: Vec<u8>,
    limit: usize,
) -> Result<(Vec<u8>, bool)> {
    if bytes.len() > limit {
        bytes.truncate(limit);
        trim_incomplete_utf8(&mut bytes)?;
        let _ = child.kill().await;
        return Ok((bytes, true));
    }
    let status = child
        .wait()
        .await
        .map_err(|_| ToolError::GitError("Could not wait for Git".into()))?;
    validate_exit(args, status, &bytes)?;
    Ok((bytes, false))
}

async fn read_page(
    child: &mut tokio::process::Child,
    offset: usize,
    limit: usize,
) -> Result<Vec<u8>> {
    let mut stdout = child
        .stdout
        .take()
        .ok_or(ToolError::InternalError("Missing stdout"))?;
    tokio::io::copy(
        &mut (&mut stdout).take(offset as u64),
        &mut tokio::io::sink(),
    )
    .await
    .map_err(|_| ToolError::InternalError("Git read failed"))?;
    let mut bytes = Vec::new();
    stdout
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| ToolError::InternalError("Git read failed"))?;
    Ok(bytes)
}

fn trim_incomplete_utf8(bytes: &mut Vec<u8>) -> Result<()> {
    if let Err(error) = std::str::from_utf8(bytes)
        && error.error_len().is_none()
    {
        bytes.truncate(error.valid_up_to());
        if bytes.is_empty() {
            return Err(ToolError::InvalidParams(
                "max_bytes is too small for a UTF-8 character",
            ));
        }
    }
    Ok(())
}

fn validate_exit(args: &[&str], status: std::process::ExitStatus, bytes: &[u8]) -> Result<()> {
    let code = status.code().unwrap_or(-1);
    // diff --check exits with 2 when it reports findings.
    if status.success() || (code == 2 && args.contains(&"--check") && !bytes.is_empty()) {
        return Ok(());
    }
    let operation = args[0];
    Err(ToolError::GitError(format!(
        "Git {operation} failed (exit {code})"
    )))
}

async fn read_stdout(child: &mut tokio::process::Child, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    child
        .stdout
        .take()
        .ok_or(ToolError::InternalError("Missing stdout"))?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| ToolError::InternalError("Git read failed"))?;
    Ok(bytes)
}

const FLAGS: &[&str] = &[
    "diff",
    "--no-color",
    "--no-ext-diff",
    "--no-textconv",
    "--ignore-submodules=all",
    "--no-renames",
];

fn validate_diff(d: &Diff) -> Result<usize> {
    validate_comparison(&d.mode, d.base.as_deref())?;
    if d.offset_bytes.is_some() && !matches!(d.format, Format::Patch) {
        return Err(ToolError::InvalidParams(
            "offset_bytes requires patch format",
        ));
    }
    if d.offset_bytes.unwrap_or(0) > usize::MAX - LIMIT {
        return Err(ToolError::InvalidParams("offset_bytes is too large"));
    }
    output_limit(d.max_bytes, &d.paths, matches!(d.format, Format::Patch))
}

fn output_limit(max_bytes: Option<usize>, paths: &[PathBuf], patch: bool) -> Result<usize> {
    let limit = max_bytes.unwrap_or(16384);
    if !(1..=LIMIT).contains(&limit) {
        let pagination = if patch {
            "; use next_offset as offset_bytes for patch pagination"
        } else {
            ""
        };
        return Err(ToolError::InvalidLimit(format!(
            "max_bytes {limit} must be 1..65536; narrow paths{pagination}"
        )));
    }
    validate_paths(paths)?;
    Ok(limit)
}

pub async fn diff(roots: &[PathBuf], d: Diff) -> Result<Value> {
    let limit = validate_diff(&d)?;
    let repo = Repo::open(roots, &d.directory).await?;
    let mut args = FLAGS.to_vec();
    let target = comparison(&repo, d.mode, d.base).await?;
    args.extend(target.as_deref());
    args.push(match d.format {
        Format::Stat => "--stat",
        Format::Patch => "--patch",
    });
    args.push("--");
    diff_output(&repo, &args, &d.paths, d.format, d.offset_bytes, limit).await
}

async fn diff_output(
    repo: &Repo,
    args: &[&str],
    paths: &[PathBuf],
    format: Format,
    offset: Option<usize>,
    limit: usize,
) -> Result<Value> {
    if matches!(format, Format::Patch) {
        let offset = offset.unwrap_or(0);
        let (bytes, truncated) = repo.page(args, paths, offset, limit).await?;
        let output = std::str::from_utf8(&bytes)
            .map_err(|_| ToolError::InvalidParams("Diff contains non-UTF-8 bytes; narrow paths"))?;
        let next = truncated.then_some(offset + bytes.len());
        return Ok(
            json!({"output":output,"bytes":bytes.len(),"truncated":truncated,"next_offset":next}),
        );
    }
    let (bytes, truncated) = repo.run(args, paths, limit).await?;
    Ok(json!({"output":String::from_utf8_lossy(&bytes),"bytes":bytes.len(),"truncated":truncated}))
}

async fn comparison(repo: &Repo, mode: Mode, base: Option<String>) -> Result<Option<String>> {
    match base {
        Some(name) => repo.resolve(&name).await.map(Some),
        None if matches!(mode, Mode::Staged) => Ok(Some("--cached".into())),
        None => Ok(None),
    }
}

fn validate_comparison(mode: &Mode, base: Option<&str>) -> Result<()> {
    match (mode, base) {
        (Mode::Base, None | Some("")) => Err(ToolError::InvalidParams(
            "mode 'base' requires a non-empty base ref or commit ID",
        )),
        (Mode::Base, Some(_)) | (_, None) => Ok(()),
        (_, Some(_)) => Err(ToolError::InvalidParams(
            "remove base or set mode to 'base'",
        )),
    }
}

fn validate_paths(paths: &[PathBuf]) -> Result<()> {
    if paths.len() > 64
        || paths.iter().any(|p| {
            p.as_os_str().is_empty()
                || p.as_os_str().len() > 4096
                || p.components().any(|c| !matches!(c, Component::Normal(_)))
        })
    {
        return Err(ToolError::InvalidParams(
            "Use up to 64 relative literal paths without traversal",
        ));
    }
    Ok(())
}

pub async fn inspect(roots: &[PathBuf], i: Inspect) -> Result<Value> {
    let repo = Repo::open(roots, &i.directory).await?;
    let raw = repo
        .read(&[
            "status",
            "--porcelain=v2",
            "--branch",
            "--no-ahead-behind",
            "--no-renames",
            "--ignore-submodules=all",
            "-uall",
            "-z",
        ])
        .await?;
    let mut result = status(&raw);
    result["directory"] = json!(repo.0);
    if let Some(base) = i.base {
        result["base"] = json!(repo.resolve(&base).await?)
    }
    if i.summary {
        result["unstaged_stat"] = json!(shortstat(&repo, false).await?);
        result["staged_stat"] = json!(shortstat(&repo, true).await?);
    }
    Ok(result)
}

async fn shortstat(repo: &Repo, staged: bool) -> Result<String> {
    let mut args = FLAGS.to_vec();
    if staged {
        args.push("--cached")
    }
    args.extend(["--shortstat", "--"]);
    Ok(repo.read(&args).await?.trim().to_owned())
}

fn status(raw: &str) -> Value {
    let mut head = None;
    let mut branch = None;
    let mut detached = false;
    let mut counts = [0usize; 5];
    for line in raw.split_terminator('\0') {
        if let Some(v) = line.strip_prefix("# branch.oid ") {
            head = Some(v).filter(|s| *s != "(initial)")
        } else if let Some(v) = line.strip_prefix("# branch.head ") {
            detached = v == "(detached)";
            branch = (!detached).then_some(v)
        } else {
            count(line.as_bytes(), &mut counts);
        }
    }
    let [changed, staged, unstaged, untracked, conflicts] = counts;
    json!({"head":head,"branch":branch,"detached":detached,"base":null,"status":{"changed":changed,"staged":staged,"unstaged":unstaged,"untracked":untracked,"conflicts":conflicts}})
}

fn count(line: &[u8], counts: &mut [usize; 5]) {
    match line {
        [b'1', b' ', x, y, ..] => {
            counts[1] += usize::from(*x != b'.');
            counts[2] += usize::from(*y != b'.')
        }
        [b'?', ..] => counts[3] += 1,
        [b'u', ..] => counts[4] += 1,
        _ => return,
    }
    counts[0] += 1;
}
