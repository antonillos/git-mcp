use super::{Repo, Result, ToolError};
use rmcp::schemars::{self, JsonSchema};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::PathBuf, process::Stdio, time::Duration};
use tokio::{io::AsyncReadExt, process::ChildStderr};

const MAX_REMOTES: usize = 64;
const MAX_REFS: usize = 256;
const MAX_CONFLICT_BYTES: usize = 1024 * 1024;
const STDERR_LIMIT: usize = 4096;
const URL_CHARS: usize = 2048;
const FETCH_TIMEOUT: Duration = Duration::from_secs(60);
const SSH: &str = "ssh -oBatchMode=yes -oStrictHostKeyChecking=yes";

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Remotes {
    directory: PathBuf,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Fetch {
    directory: PathBuf,
    /// Remote name from repo_remote_list. Omit when url is provided.
    remote: Option<String>,
    /// HTTPS or SSH repository URL. Omit when remote is provided.
    url: Option<String>,
    /// Optional fetch refspec src:dst. dst must start with refs/remotes/; other destinations are refused. Omit dst for a FETCH_HEAD-only fetch.
    refspec: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Preview {
    directory: PathBuf,
    /// Commit or ref to merge into the current HEAD, such as upstream/main.
    commit: String,
}

/// Credential-free remote entries from `git remote --verbose` output.
fn remote_entries(text: &str) -> Result<Vec<Value>> {
    let mut remotes = Vec::new();
    for (name, url) in parse_remote_lines(text) {
        if remotes.len() == MAX_REMOTES {
            return Err(ToolError::InternalError(
                "Remote list exceeds the supported count",
            ));
        }
        remotes.push(json!({
            "name": name,
            "fetch_url": clamp_url(&strip_credentials(url)),
            "push_url": Value::Null,
        }));
    }
    Ok(remotes)
}

/// Parse `git remote --verbose` lines into (name, fetch URL) pairs.
/// Names are validated; lines that only carry push URLs are ignored.
fn parse_remote_lines(text: &str) -> Vec<(&str, &str)> {
    text.lines()
        .filter_map(|line| line.split_once('\t'))
        .filter_map(|(name, rest)| Some((name, rest.strip_suffix(" (fetch)")?)))
        .filter(|(name, _)| valid_remote_name(name))
        .collect()
}

/// Strip userinfo credentials from a URL, including percent-encoded values.
fn strip_credentials(url: &str) -> String {
    let Some(scheme_end) = url.find("://") else {
        return url.to_owned();
    };
    let scheme = &url[..scheme_end];
    let rest = &url[scheme_end + 3..];
    match credentialed_host(scheme, rest) {
        Some(host) => format!("{scheme}://{host}"),
        None => url.to_owned(),
    }
}

/// The credential-free host of a known-scheme URL body, or None when the URL keeps as-is.
fn credentialed_host<'a>(scheme: &'a str, rest: &'a str) -> Option<&'a str> {
    if !matches!(
        scheme,
        "http" | "https" | "ssh" | "git" | "git+ssh" | "ftp" | "ftps" | "rsync" | "file"
    ) || scheme.contains([' ', '\t', '\r', '\n'])
        || rest.contains("//")
    {
        return None;
    }
    let (userinfo, host) = rest.split_once('@')?;
    (!userinfo.is_empty() && !userinfo.contains(['/', '\0'])).then_some(host)
}

/// Clamp a URL to a bounded number of characters for structured output.
fn clamp_url(url: &str) -> &str {
    match url.char_indices().nth(URL_CHARS) {
        Some((offset, _)) => &url[..offset],
        None => url,
    }
}

fn valid_remote_name(name: &str) -> bool {
    !name.starts_with('-')
        && (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
        && !matches!(name, "." | "..")
}

fn valid_branch(branch: &str) -> bool {
    (1..=256).contains(&branch.len())
        && branch
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._/-".contains(&b))
        && !branch.starts_with('-')
        && !branch.ends_with('/')
        && !branch.contains("..")
}

fn valid_url(url: &str) -> bool {
    (1..=2048).contains(&url.len())
        && !url.contains([' ', '\t', '\r', '\n', '\0'])
        && (url.starts_with("https://") || valid_ssh_shape(url))
}

fn valid_ssh_user(user: &str) -> bool {
    (1..=64).contains(&user.len())
        && user
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
}

/// Common SSH shapes: scp-like user@host:path and ssh://user@host/path.
fn valid_ssh_shape(url: &str) -> bool {
    match url.strip_prefix("ssh://") {
        Some(rest) => valid_ssh_authority(authority_host(rest)),
        None => url
            .split_once(':')
            .and_then(|(host_part, path)| scp_host(host_part, path))
            .is_some(),
    }
}

/// The authority of an ssh:// URL up to the first '/', '?' or '#'.
fn authority_host(rest: &str) -> &str {
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    match authority.rsplit_once('@') {
        Some((_, host)) => host,
        None => authority,
    }
}

/// Validate the bracketed or bare host of an ssh:// authority.
fn valid_ssh_authority(host: &str) -> bool {
    match host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        Some(body) => {
            !body.is_empty()
                && body
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.')
        }
        None => valid_host_name(host),
    }
}

/// Validate and extract the host of a scp-like URL, rejecting empty or absolute paths.
fn scp_host<'a>(host_part: &'a str, path: &'a str) -> Option<&'a str> {
    if host_part.is_empty() || path.is_empty() || path.starts_with('/') {
        return None;
    }
    let host = match host_part.rsplit_once('@') {
        Some((user, host)) if valid_ssh_user(user) => host,
        Some(_) => return None,
        None => host_part,
    };
    (!host.is_empty() && valid_host_name(host)).then_some(host)
}

fn valid_host_name(host: &str) -> bool {
    host.starts_with(|c: char| c.is_ascii_alphanumeric())
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
}

fn valid_ref_component(value: &str) -> bool {
    (1..=64).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
        && !matches!(value, "." | "..")
        && !value.ends_with(".lock")
}

/// Explicit refspecs may only write below refs/remotes.
fn valid_refspec_destination(dst: &str) -> bool {
    dst.len() <= 512
        && dst
            .strip_prefix("refs/remotes/")
            .is_some_and(|rest| rest.split('/').all(valid_ref_component))
}

struct Refspec {
    raw: String,
    destination: String,
}

fn parse_refspec(raw: &str) -> Result<Refspec> {
    let body = raw.strip_prefix('+').unwrap_or(raw);
    let (source, destination) = match body.split_once(':') {
        Some((source, dst)) => (source, Some(dst)),
        None => (body, Some("")),
    };
    if !valid_branch(source) {
        return Err(ToolError::InvalidParams(
            "Expected a valid refspec source ref",
        ));
    }
    match destination {
        Some(dst) if !dst.is_empty() && valid_refspec_destination(dst) => Ok(Refspec {
            raw: raw.to_owned(),
            destination: dst.to_owned(),
        }),
        _ => Err(ToolError::InvalidDestination(
            "Refspecs must write below refs/remotes".into(),
        )),
    }
}

/// The destination of a configured fetch refspec: like an explicit refspec
/// destination but with one glob wildcard component allowed per level,
/// matching how Git writes default remote fetch specs.
fn valid_configured_destination(dst: &str) -> bool {
    dst.len() <= 512
        && dst.strip_prefix("refs/remotes/").is_some_and(|rest| {
            rest.split('/').all(|component| {
                component == "*" || (!component.contains('*') && valid_ref_component(component))
            })
        })
}

/// Validate every configured refspec of a remote before a plain fetch.
/// A plain fetch applies these refspecs inside Git, so each destination
/// must stay under refs/remotes for the tool to remain worktree-ref
/// read-only, whatever the repository's configuration says. Sources are
/// not written and only need bounding; a source-only spec updates
/// FETCH_HEAD alone and is harmless.
async fn validate_configured_refspecs(repo: &Repo, remote: &str) -> Result<()> {
    let text = repo
        .read(&["config", "--get-all", &format!("remote.{remote}.fetch")])
        .await
        .unwrap_or_default();
    validate_configured_spec_text(&text)
}

/// Classify a remote's configured fetch refspec text; exported for tests.
fn validate_configured_spec_text(text: &str) -> Result<()> {
    for line in text.lines() {
        let spec = line.trim().strip_prefix('+').unwrap_or(line.trim());
        if spec.is_empty() || spec.len() > 1024 {
            continue;
        }
        if let Some((_, dst)) = spec.split_once(':')
            && !valid_configured_destination(dst)
        {
            return Err(ToolError::InvalidDestination(
                "Remote has a configured fetch refspec outside refs/remotes".into(),
            ));
        }
    }
    Ok(())
}

pub async fn remote_list(roots: &[PathBuf], input: Remotes) -> Result<Value> {
    let repo = Repo::open(roots, &input.directory).await?;
    let text = repo.read(&["remote", "--verbose"]).await?;
    let mut remotes = remote_entries(&text)?;
    for remote in &mut remotes {
        let name = remote["name"].as_str().unwrap_or_default().to_owned();
        remote["push_url"] = push_url(&repo, &name).await;
    }
    let branch = repo
        .read(&["symbolic-ref", "--quiet", "--short", "HEAD"])
        .await
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|name| valid_branch(name));
    let upstream = match &branch {
        Some(branch) => configured_upstream(&repo, branch).await,
        None => None,
    };
    Ok(json!({"remotes":remotes,"branch":branch,"upstream":upstream}))
}

/// Resolve the configured upstream of the current branch from Git configuration.
/// The tracking ref itself does not need to exist yet.
async fn configured_upstream(repo: &Repo, branch: &str) -> Option<String> {
    let remote = repo
        .read(&["config", "--get", &format!("branch.{branch}.remote")])
        .await
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|name| !name.is_empty() && name.len() <= 64 && !name.contains(".."))?;
    let merge = repo
        .read(&["config", "--get", &format!("branch.{branch}.merge")])
        .await
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|name| valid_branch(name))?;
    let short = match merge.strip_prefix("refs/heads/") {
        Some(short) => short,
        None => return None,
    };
    if remote == "." {
        return Some(short.to_owned());
    }
    if !valid_remote_name(&remote) {
        return None;
    }
    Some(format!("{remote}/{short}"))
}

async fn push_url(repo: &Repo, name: &str) -> Value {
    match repo.read(&["remote", "get-url", "--push", name]).await {
        Ok(text) => match text
            .lines()
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()[..]
        {
            [only] => json!(clamp_url(&strip_credentials(only))),
            _ => Value::Null,
        },
        Err(_) => Value::Null,
    }
}

/// Fetch source: a configured remote name or a repository URL.
enum Source {
    Remote(String),
    Url(String),
}

impl Source {
    fn argument(&self) -> &str {
        match self {
            Source::Remote(name) => name,
            Source::Url(url) => url,
        }
    }
}

fn fetch_source(input: &Fetch) -> Result<Source> {
    match (&input.remote, &input.url) {
        (Some(remote), None) if valid_remote_name(remote) => Ok(Source::Remote(remote.to_owned())),
        (Some(_), None) => Err(ToolError::InvalidParams(
            "Expected a remote name from repo_remote_list",
        )),
        (None, Some(url)) if valid_url(url) => Ok(Source::Url(url.to_owned())),
        (None, Some(_)) => Err(ToolError::InvalidParams(
            "Expected an HTTPS or SSH repository URL",
        )),
        (Some(_), Some(_)) => Err(ToolError::InvalidParams("Provide remote or url, not both")),
        (None, None) => Err(ToolError::InvalidParams("Provide remote or url")),
    }
}

pub async fn fetch(roots: &[PathBuf], input: Fetch) -> Result<Value> {
    let (source, spec) = fetch_request(&input)?;
    let repo = Repo::open(roots, &input.directory).await?;
    // A plain fetch applies the remote's configured refspecs; every one of
    // them must also write below refs/remotes to keep the tool read-only.
    if let (Source::Remote(name), None) = (&source, spec.as_ref()) {
        validate_configured_refspecs(&repo, name).await?;
    }
    let before = snapshot(&repo, &source, spec.as_ref()).await?;
    run_fetch(&repo, &source, spec.as_ref()).await?;
    let after = snapshot(&repo, &source, spec.as_ref()).await?;
    Ok(fetch_response(
        &source,
        &before,
        &after,
        fetch_head(&repo).await,
    ))
}

/// The validated fetch source and optional refspec from the request.
fn fetch_request(input: &Fetch) -> Result<(Source, Option<Refspec>)> {
    let source = fetch_source(input)?;
    let spec = match input.refspec.as_deref() {
        Some(raw) => Some(parse_refspec(raw)?),
        None => None,
    };
    Ok((source, spec))
}

/// The bounded fetch response from the tracked ref delta and FETCH_HEAD summary.
fn fetch_response(
    source: &Source,
    before: &BTreeMap<String, String>,
    after: &BTreeMap<String, String>,
    head: Value,
) -> Value {
    json!({
        "ok": true,
        "source": source_payload(source),
        "refs": ref_changes(before, after),
        "fetch_head": head,
    })
}

/// The bounded, credential-free source descriptor for fetch output.
fn source_payload(source: &Source) -> Value {
    match source {
        Source::Remote(name) => json!({"remote": name}),
        Source::Url(url) => json!({"url": clamp_url(&strip_credentials(url))}),
    }
}

/// Snapshot the refs the fetch may update, as a bounded refname to OID map.
async fn snapshot(
    repo: &Repo,
    source: &Source,
    spec: Option<&Refspec>,
) -> Result<BTreeMap<String, String>> {
    let pattern = match spec {
        Some(spec) if !spec.destination.is_empty() => spec.destination.clone(),
        Some(_) => String::new(),
        None => match source {
            Source::Remote(name) => format!("refs/remotes/{name}/*"),
            Source::Url(_) => String::new(),
        },
    };
    if pattern.is_empty() {
        return Ok(BTreeMap::new());
    }
    tracking_refs(repo, &pattern).await
}

async fn tracking_refs(repo: &Repo, pattern: &str) -> Result<BTreeMap<String, String>> {
    let text = repo
        .read(&["for-each-ref", "--format=%(refname) %(objectname)", pattern])
        .await?;
    let mut refs = BTreeMap::new();
    for line in text.lines() {
        if refs.len() == MAX_REFS {
            return Err(ToolError::InternalError(
                "Remote-tracking refs exceed the supported count",
            ));
        }
        let Some((refname, oid)) = line.rsplit_once(' ') else {
            continue;
        };
        if !(oid.len() == 40 || oid.len() == 64) || !oid.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        refs.insert(refname.to_owned(), oid.to_owned());
    }
    Ok(refs)
}

fn ref_changes(before: &BTreeMap<String, String>, after: &BTreeMap<String, String>) -> Vec<Value> {
    after
        .iter()
        .filter(|(refname, oid)| before.get(*refname) != Some(*oid))
        .take(MAX_REFS)
        .map(|(refname, oid)| {
            json!({"ref": refname, "commit": oid, "new": !before.contains_key(refname)})
        })
        .collect()
}

/// Run a bounded fetch that touches only remote-tracking refs and FETCH_HEAD.
async fn run_fetch(repo: &Repo, source: &Source, spec: Option<&Refspec>) -> Result<()> {
    let mut args: Vec<String> = vec![
        "-c".into(),
        "protocol.https.allow=always".into(),
        "-c".into(),
        "protocol.ssh.allow=always".into(),
        "-c".into(),
        "protocol.file.allow=user".into(),
        "fetch".into(),
        "--quiet".into(),
        "--no-tags".into(),
        "--no-prune".into(),
        "--no-auto-maintenance".into(),
        "--no-recurse-submodules".into(),
        source.argument().to_owned(),
    ];
    if let Some(spec) = spec {
        args.push(spec.raw.clone());
    }
    let args = args.iter().map(String::as_str).collect::<Vec<_>>();
    tokio::time::timeout(FETCH_TIMEOUT, async {
        let mut child = repo
            .command(&args)
            .env("GIT_SSH_COMMAND", SSH)
            .env("GIT_SSH_VARIANT", "ssh")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| ToolError::GitError(format!("Could not start Git ({:?})", e.kind())))?;
        if let Some(stderr) = child.stderr.take() {
            drain(stderr).await;
        }
        let status = child
            .wait()
            .await
            .map_err(|_| ToolError::GitError("Could not wait for Git".into()))?;
        if !status.success() {
            let code = status.code().unwrap_or(-1);
            return Err(ToolError::GitError(format!(
                "Git fetch failed (exit {code}); verify the remote or URL"
            )));
        }
        Ok(())
    })
    .await
    .map_err(|_| ToolError::Timeout("Git fetch timed out"))?
}

/// Drain Git stderr with a memory bound, discarding the contents.
async fn drain(stderr: ChildStderr) {
    let mut bounded = Vec::new();
    let mut limited = stderr.take(STDERR_LIMIT as u64);
    let _ = limited.read_to_end(&mut bounded).await;
    let _ = tokio::io::copy(&mut limited, &mut tokio::io::sink()).await;
}

/// Resolve FETCH_HEAD to a single OID summary without exposing its contents.
async fn fetch_head(repo: &Repo) -> Value {
    match repo.read(&["rev-parse", "--verify", "FETCH_HEAD"]).await {
        Ok(text) => {
            let oid = text.trim();
            if (oid.len() == 40 || oid.len() == 64) && oid.bytes().all(|b| b.is_ascii_hexdigit()) {
                json!({"commit": oid})
            } else {
                Value::Null
            }
        }
        Err(_) => Value::Null,
    }
}

/// Preview a merge of the given commit into HEAD without touching the worktree or index.
pub async fn merge_preview(roots: &[PathBuf], input: Preview) -> Result<Value> {
    let repo = Repo::open(roots, &input.directory).await?;
    let commit = repo.resolve(&input.commit).await?;
    let ours = head_commit(&repo).await?;
    let (clean, tree, paths) = merge_tree(&repo, &ours, &commit).await?;
    let mut result = json!({"clean": clean, "head": ours, "commit": commit, "tree": tree});
    if !clean {
        let mut conflicts = Vec::new();
        for path in paths {
            conflicts.push(json!({"path": path, "hunks": hunk_count(&repo, &tree, &path).await?}));
        }
        result["conflicts"] = json!(conflicts);
    }
    Ok(result)
}

/// The commit ID at HEAD of the preview target checkout.
async fn head_commit(repo: &Repo) -> Result<String> {
    let ours = repo
        .read(&["rev-parse", "--verify", "HEAD"])
        .await
        .map_err(|_| ToolError::InvalidCheckout("Expected a commit at HEAD"))?;
    let ours = ours.trim();
    (!ours.is_empty())
        .then(|| ours.to_owned())
        .ok_or(ToolError::InvalidCheckout("Expected a commit at HEAD"))
}

/// Run git merge-tree --write-tree and classify the exit status.
async fn merge_tree(repo: &Repo, ours: &str, theirs: &str) -> Result<(bool, String, Vec<String>)> {
    tokio::time::timeout(
        Duration::from_secs(15),
        merge_tree_process(repo, ours, theirs),
    )
    .await
    .map_err(|_| ToolError::Timeout("Git timed out"))?
}

async fn merge_tree_process(
    repo: &Repo,
    ours: &str,
    theirs: &str,
) -> Result<(bool, String, Vec<String>)> {
    let mut child = spawn_merge_tree(repo, ours, theirs)?;
    let bytes = read_limited_stdout(&mut child).await?;
    let status = child
        .wait()
        .await
        .map_err(|_| ToolError::GitError("Could not wait for Git".into()))?;
    parse_merge_tree(status.code().unwrap_or(-1), &bytes)
}

/// Spawn merge-tree --write-tree with a bounded stdout pipe.
fn spawn_merge_tree(repo: &Repo, ours: &str, theirs: &str) -> Result<tokio::process::Child> {
    let args = [
        "merge-tree",
        "--write-tree",
        "--name-only",
        "--no-messages",
        "-z",
        ours,
        theirs,
    ];
    repo.command(&args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| ToolError::GitError(format!("Could not start Git ({:?})", e.kind())))
}

/// Read up to LIMIT+1 bytes of stdout; larger output is rejected upstream.
async fn read_limited_stdout(child: &mut tokio::process::Child) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        let mut stdout = stdout;
        tokio::io::AsyncReadExt::take(&mut stdout, (super::LIMIT + 1) as u64)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| ToolError::InternalError("Git read failed"))?;
    }
    if bytes.len() > super::LIMIT {
        return Err(ToolError::InternalError(
            "Merge metadata exceeds the output limit",
        ));
    }
    Ok(bytes)
}

fn parse_merge_tree(code: i32, bytes: &[u8]) -> Result<(bool, String, Vec<String>)> {
    let text = String::from_utf8(bytes.to_vec())
        .map_err(|_| ToolError::InternalError("Expected UTF-8 merge metadata"))?;
    let mut parts = text.split('\0');
    let tree = parts.next().unwrap_or_default();
    if !valid_oid(tree) {
        return Err(ToolError::InternalError("Unexpected Git merge-tree output"));
    }
    let paths = conflict_paths(parts)?;
    if code != 0 && paths.is_empty() {
        return Err(ToolError::InternalError("Unexpected Git merge-tree output"));
    }
    Ok((code == 0, tree.to_owned(), paths))
}

/// Collect the bounded conflict path list after the tree ID.
fn conflict_paths(parts: std::str::Split<'_, char>) -> Result<Vec<String>> {
    let mut paths = Vec::new();
    for part in parts {
        if part.is_empty() {
            break;
        }
        if paths.len() == MAX_REFS {
            return Err(ToolError::InternalError(
                "Conflict list exceeds the supported count",
            ));
        }
        paths.push(part.to_owned());
    }
    Ok(paths)
}

fn valid_oid(value: &str) -> bool {
    (value.len() == 40 || value.len() == 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Count conflict hunks for one path inside the merged tree, without emitting content.
async fn hunk_count(repo: &Repo, tree: &str, path: &str) -> Result<Option<usize>> {
    let outcome = repo
        .run(
            &["cat-file", "-p", &format!("{tree}:{path}")],
            &[],
            MAX_CONFLICT_BYTES,
        )
        .await;
    match outcome {
        Ok((bytes, false)) => Ok(Some(count_conflict_hunks(&String::from_utf8_lossy(&bytes)))),
        Ok(_) | Err(_) => Ok(None),
    }
}

/// Count completed conflict hunks from conflict markers alone.
fn count_conflict_hunks(text: &str) -> usize {
    let mut stage = 0;
    let mut hunks = 0;
    for line in text.lines() {
        match stage {
            0 if line.starts_with("<<<<<<<") => stage = 1,
            1 if line.starts_with("=======") => stage = 2,
            2 if line.starts_with(">>>>>>>") => {
                hunks += 1;
                stage = 0;
            }
            _ => {}
        }
    }
    hunks
}

#[cfg(test)]
#[path = "../../tests/unit/sync_parsing.rs"]
mod parsing_tests;
