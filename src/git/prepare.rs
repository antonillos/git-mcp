use super::{
    Format, Repo, Result, ToolError, delivery, diff_args, diff_formats, pre_push, snapshot,
};
use gix::{hash, objs as object};
use rmcp::schemars::{self, JsonSchema};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    time::Duration,
};

const PLAN_LIMIT: usize = 256 * 1024;
const FILE_LIMIT: u64 = 16 * 1024 * 1024;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Request {
    directory: PathBuf,
    /// Full checkout snapshot. It must match before and after preparation.
    expected_snapshot: String,
    /// Additional caller-supplied review snapshots and their original scopes.
    #[serde(default)]
    review_snapshots: Vec<snapshot::Review>,
    /// Literal paths to include, with descendants. Omit for all changed paths.
    paths: Option<Vec<PathBuf>>,
    /// Literal paths to exclude, with descendants; takes precedence over paths.
    #[serde(default)]
    exclude_paths: Vec<PathBuf>,
    subject: String,
    repository: String,
    /// Explicit push destination. Mandatory to plan a push from detached HEAD.
    target_branch: Option<String>,
}

pub async fn prepare(roots: &[PathBuf], input: Request) -> Result<Value> {
    validate_input(&input)?;
    let repo = Repo::open(roots, &input.directory).await?;
    snapshot::require(&repo, &input.expected_snapshot).await?;
    validate_reviews(&repo, &input.review_snapshots).await?;
    let (checkout, manifest) = tokio::try_join!(checkout_state(&repo), manifests(&repo))?;
    let result = plan(&input, checkout, manifest)?;
    snapshot::require(&repo, &input.expected_snapshot).await?;
    Ok(result)
}

async fn validate_reviews(repo: &Repo, reviews: &[snapshot::Review]) -> Result<()> {
    for review in reviews {
        snapshot::require_review(repo, review).await?;
    }
    Ok(())
}

fn validate_input(input: &Request) -> Result<()> {
    super::validate_paths(input.paths.as_deref().unwrap_or(&[]))?;
    super::validate_paths(&input.exclude_paths)?;
    delivery::validate_repository(&input.repository)?;
    if let Some(target) = &input.target_branch {
        pre_push::branch_ref(target)?;
    }
    validate_subject(&input.subject)?;
    validate_selection(input)
}

fn validate_selection(input: &Request) -> Result<()> {
    if input.paths.as_ref().is_some_and(Vec::is_empty) || input.review_snapshots.len() > 8 {
        return Err(ToolError::InvalidParams(
            "Supply nonempty paths and at most eight review snapshots",
        ));
    }
    Ok(())
}

fn validate_subject(subject: &str) -> Result<()> {
    if subject.trim() != subject
        || subject.is_empty()
        || subject.chars().count() > 69
        || subject.chars().any(char::is_control)
    {
        return Err(ToolError::InvalidParams(
            "Expected a single-line subject of 1 to 69 characters",
        ));
    }
    Ok(())
}

struct Checkout {
    head: Option<String>,
    branch: Option<String>,
    parents: Vec<String>,
}

async fn checkout_state(repo: &Repo) -> Result<Checkout> {
    let (head, branch, merge) = tokio::try_join!(
        snapshot::optional_metadata(repo, &["rev-parse", "--verify", "-q", "HEAD"]),
        snapshot::optional_metadata(repo, &["symbolic-ref", "-q", "HEAD"]),
        snapshot::merge_heads(repo),
    )?;
    let head = metadata_line(&head)?;
    let parents = commit_parents(repo, head.as_deref(), &merge)?;
    Ok(Checkout {
        head,
        branch: local_branch(&branch)?,
        parents,
    })
}

fn commit_parents(repo: &Repo, head: Option<&str>, merge: &[u8]) -> Result<Vec<String>> {
    let mut parents: Vec<_> = head.map(str::to_owned).into_iter().collect();
    if merge.is_empty() {
        return Ok(parents);
    }
    let head = head.ok_or(ToolError::InvalidCheckout(
        "Merge metadata requires a commit at HEAD",
    ))?;
    let git = gix::open_opts(
        &repo.0,
        gix::open::Options::isolated().config_overrides(["core.useReplaceRefs=false"]),
    )
    .map_err(|_| ToolError::InvalidCheckout("Unable to read recorded merge parents"))?;
    let records = std::str::from_utf8(merge).map_err(|_| invalid_parent())?;
    for parent in records.split_terminator('\n') {
        validate_parent(&git, head, parent)?;
        parents.push(parent.to_owned());
    }
    Ok(parents)
}

fn invalid_parent() -> ToolError {
    ToolError::InvalidCheckout("Invalid recorded merge parent")
}

fn validate_parent(git: &gix::Repository, head: &str, parent: &str) -> Result<()> {
    let oid = gix::ObjectId::from_hex(parent.as_bytes()).map_err(|_| invalid_parent())?;
    if parent.len() != head.len() || parent.contains(|c: char| c.is_ascii_uppercase()) {
        return Err(invalid_parent());
    }
    git.find_commit(oid).map_err(|_| invalid_parent())?;
    Ok(())
}

fn local_branch(bytes: &[u8]) -> Result<Option<String>> {
    metadata_line(bytes)?
        .map(|name| {
            name.strip_prefix("refs/heads/")
                .map(str::to_owned)
                .ok_or(ToolError::InvalidCheckout(
                    "Expected HEAD to refer to a local branch",
                ))
        })
        .transpose()
}

fn metadata_line(bytes: &[u8]) -> Result<Option<String>> {
    if bytes.is_empty() {
        return Ok(None);
    }
    std::str::from_utf8(bytes)
        .ok()
        .and_then(|line| line.strip_suffix('\n'))
        .map(|line| Some(line.to_owned()))
        .ok_or(ToolError::InternalError("Invalid checkout metadata"))
}

struct Manifest {
    staged: Vec<Value>,
    unstaged: Vec<Value>,
    untracked: Vec<Value>,
}

async fn manifests(repo: &Repo) -> Result<Manifest> {
    let mut staged_args = diff_args(Some("--cached"), Format::Manifest);
    let mut unstaged_args = diff_args(None, Format::Manifest);
    let modifiers = ["--ignore-submodules=none", "--ita-invisible-in-index"];
    staged_args.splice(staged_args.len() - 1..staged_args.len() - 1, modifiers);
    unstaged_args.insert(unstaged_args.len() - 1, "--ignore-submodules=none");
    let (staged, unstaged, untracked) = tokio::try_join!(
        tracked(repo, &staged_args),
        tracked(repo, &unstaged_args),
        untracked(repo),
    )?;
    Ok(Manifest {
        staged,
        unstaged,
        untracked,
    })
}

fn oversized() -> ToolError {
    ToolError::InvalidParams("Delivery manifest exceeds its complete output limit")
}

async fn tracked(repo: &Repo, args: &[&str]) -> Result<Vec<Value>> {
    let (mut entries, _, truncated) =
        diff_formats::manifest_rows(repo, args, &[], PLAN_LIMIT).await?;
    if truncated {
        return Err(oversized());
    }
    entries.sort_by(|left, right| row_path(left).cmp(row_path(right)));
    Ok(entries)
}

async fn untracked(repo: &Repo) -> Result<Vec<Value>> {
    let args = ["ls-files", "--others", "--exclude-standard", "-z", "--"];
    let (bytes, truncated) = repo.run(&args, &[], PLAN_LIMIT).await?;
    if truncated {
        return Err(oversized());
    }
    let paths = std::str::from_utf8(&bytes)
        .map_err(|_| ToolError::InvalidParams("Delivery manifest requires UTF-8 paths"))?;
    let kind = object_hash_kind(repo).await?;
    hash_new_files(repo, paths, kind).await
}

async fn object_hash_kind(repo: &Repo) -> Result<hash::Kind> {
    let format = repo.read(&["rev-parse", "--show-object-format"]).await?;
    match format.as_str() {
        "sha1\n" => Ok(hash::Kind::Sha1),
        "sha256\n" => Ok(hash::Kind::Sha256),
        _ => Err(ToolError::InternalError("Unexpected Git object format")),
    }
}

async fn hash_new_files(repo: &Repo, paths: &str, kind: hash::Kind) -> Result<Vec<Value>> {
    let root = repo.0.clone();
    let paths = paths.to_owned();
    tokio::time::timeout(
        Duration::from_secs(15),
        tokio::task::spawn_blocking(move || new_files(&root, &paths, kind)),
    )
    .await
    .map_err(|_| ToolError::Timeout("New-file evidence timed out"))?
    .map_err(|_| ToolError::InternalError("New-file evidence reader failed"))?
}

fn new_files(root: &Path, paths: &str, kind: hash::Kind) -> Result<Vec<Value>> {
    paths
        .split_terminator('\0')
        .map(|path| new_file(root, path, kind))
        .collect()
}

fn new_file(root: &Path, path: &str, kind: hash::Kind) -> Result<Value> {
    let (mode, bytes) = snapshot::worktree_entry(root, Path::new(path), FILE_LIMIT)?.ok_or(
        ToolError::InvalidParams("New file disappeared during delivery preparation"),
    )?;
    let oid = object::compute_hash(kind, object::Kind::Blob, &bytes)
        .map_err(|_| ToolError::InternalError("Git blob hashing failed"))?;
    Ok(json!([path, "A", "000000", mode, null, oid.to_string()]))
}

impl Manifest {
    fn paths(&self) -> impl Iterator<Item = &str> {
        self.staged
            .iter()
            .chain(&self.unstaged)
            .chain(&self.untracked)
            .map(row_path)
    }
}

fn row_path(row: &Value) -> &str {
    row[0].as_str().expect("manifest path is a string")
}

fn matches(path: &str, scopes: &[PathBuf]) -> bool {
    scopes
        .iter()
        .any(|scope| Path::new(path).starts_with(scope))
}

fn included(input: &Request, path: &str) -> bool {
    input
        .paths
        .as_ref()
        .is_none_or(|paths| matches(path, paths))
        && !matches(path, &input.exclude_paths)
}

fn plan(input: &Request, checkout: Checkout, manifest: Manifest) -> Result<Value> {
    let paths: BTreeSet<_> = manifest.paths().collect();
    let (included_paths, exclusions): (Vec<_>, Vec<_>) =
        paths.into_iter().partition(|path| included(input, path));
    let detached = checkout.branch.is_none();
    let target = input.target_branch.as_ref().or(checkout.branch.as_ref());
    let result = json!({
        "head": checkout.head,
        "branch": checkout.branch,
        "detached": detached,
        "commit_parents": checkout.parents,
        "subject": input.subject,
        "destination": {"remote":"origin","repository":input.repository,"target_branch":target,"verified":false},
        "diagnosis": diagnosis(detached, target.is_some(), &manifest, input),
        "snapshot": input.expected_snapshot,
        "validated_review_snapshots": input.review_snapshots.len(),
        "authorized": false,
        "included_paths": included_paths,
        "exclusions": exclusions,
        "exclude_paths": input.exclude_paths,
        "manifest": {
            "columns": ["path","status","old_mode","new_mode","old_oid","new_oid"],
            "staged": manifest.staged,
            "unstaged": manifest.unstaged,
            "untracked": manifest.untracked,
        },
    });
    if result.to_string().len() > PLAN_LIMIT {
        return Err(oversized());
    }
    Ok(result)
}

fn diagnosis(
    detached: bool,
    target: bool,
    manifest: &Manifest,
    input: &Request,
) -> Vec<&'static str> {
    let mut notes = Vec::new();
    if detached {
        notes.push(if target {
            "detached_existing_target_required"
        } else {
            "detached_target_unspecified"
        });
    }
    if manifest
        .staged
        .iter()
        .any(|row| !included(input, row_path(row)))
    {
        notes.push("excluded_staged_changes");
    }
    if manifest
        .staged
        .iter()
        .chain(&manifest.unstaged)
        .any(|row| row[1] == "U")
    {
        notes.push("unmerged_changes");
    }
    notes
}
