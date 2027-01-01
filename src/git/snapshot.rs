use super::{Repo, Result, ToolError};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use rmcp::schemars::{self, JsonSchema};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, VecDeque},
    path::{Component, Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

const METADATA_LIMIT: usize = 4 * 1024 * 1024;
const CONTENT_LIMIT: u64 = 512 * 1024 * 1024;
const CACHE_LIMIT: usize = 8;
const INVENTORY_LIMIT: usize = 64;
const PATH_OUTPUT_LIMIT: usize = 12 * 1024;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Request {
    directory: PathBuf,
    /// Omit the status inventory when only the snapshot token is needed.
    token_only: Option<bool>,
    scope: Option<Scope>,
    paths: Option<Vec<PathBuf>>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Validate {
    directory: PathBuf,
    snapshot: String,
    scope: Option<Scope>,
    paths: Option<Vec<PathBuf>>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Review {
    snapshot: String,
    scope: Option<Scope>,
    paths: Option<Vec<PathBuf>>,
}

pub(super) async fn require_review(repo: &Repo, review: &Review) -> Result<()> {
    let selection = Selection::new(review.scope, review.paths.clone())?;
    check_selection_token(&review.snapshot, &selection)?;
    if capture_selection(repo, &selection, true).await?.token != review.snapshot {
        return Err(ToolError::InvalidParams(
            "A supplied review snapshot changed",
        ));
    }
    Ok(())
}

#[derive(Clone, Copy, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Scope {
    All,
    Staged,
}

struct Selection {
    scope: Scope,
    paths: Vec<PathBuf>,
}

impl Selection {
    fn new(scope: Option<Scope>, paths: Option<Vec<PathBuf>>) -> Result<Self> {
        if paths.as_ref().is_some_and(Vec::is_empty) {
            return Err(ToolError::InvalidParams("Snapshot paths must not be empty"));
        }
        let mut paths = paths.unwrap_or_default();
        if paths.len() > 64 || paths.iter().any(|path| !valid_selection_path(path)) {
            return Err(ToolError::InvalidParams("Invalid snapshot paths"));
        }
        paths.sort();
        paths.dedup();
        Ok(Self {
            scope: scope.unwrap_or(Scope::All),
            paths,
        })
    }

    fn full(&self) -> bool {
        self.scope == Scope::All && self.paths.is_empty()
    }

    fn includes(&self, path: &str) -> bool {
        self.paths.is_empty()
            || self
                .paths
                .iter()
                .any(|selected| Path::new(path).starts_with(selected))
    }
}

fn valid_selection_path(path: &Path) -> bool {
    let Some(text) = path.to_str() else {
        return false;
    };
    !text.is_empty()
        && text.len() <= 4096
        && !text.ends_with('/')
        && !text.split('/').any(|part| {
            part.is_empty() || part == "." || part == ".." || part.eq_ignore_ascii_case(".git")
        })
        && path
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}

pub(super) struct State {
    root: PathBuf,
    pub(super) token: String,
    pub(super) paths: BTreeMap<String, String>,
}

static CACHE: Mutex<VecDeque<State>> = Mutex::new(VecDeque::new());
struct TreeEntry {
    root: PathBuf,
    head: Vec<u8>,
    paths: Vec<PathBuf>,
    tree: Vec<u8>,
}

static TREE_CACHE: Mutex<VecDeque<TreeEntry>> = Mutex::new(VecDeque::new());

fn unavailable() -> ToolError {
    ToolError::InternalError("Could not capture complete checkout snapshot")
}

fn framed(hash: &mut Sha256, bytes: &[u8]) {
    hash.update((bytes.len() as u64).to_be_bytes());
    hash.update(bytes);
}

fn check_token(token: &str) -> Result<()> {
    let Some(hex) = token.strip_prefix("v1:") else {
        return Err(ToolError::InvalidParams("Invalid snapshot token"));
    };
    if hex.len() != 64
        || !hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(ToolError::InvalidParams("Invalid snapshot token"));
    }
    Ok(())
}

pub async fn snapshot(roots: &[PathBuf], input: Request) -> Result<Value> {
    let repo = Repo::open(roots, &input.directory).await?;
    let selection = Selection::new(input.scope, input.paths)?;
    let state = capture_selection(&repo, &selection, true).await?;
    let mut reply = if input.token_only == Some(true) {
        json!({})
    } else {
        inventory(&repo, &selection).await?
    };
    reply["snapshot"] = json!(state.token);
    remember(state)?;
    Ok(reply)
}

fn remember(state: State) -> Result<()> {
    let mut cache = CACHE.lock().map_err(|_| unavailable())?;
    cache.retain(|entry| entry.token != state.token);
    if cache.len() >= CACHE_LIMIT {
        cache.pop_front();
    }
    cache.push_back(state);
    Ok(())
}

pub async fn validate(roots: &[PathBuf], input: Validate) -> Result<Value> {
    let repo = Repo::open(roots, &input.directory).await?;
    let selection = Selection::new(input.scope, input.paths)?;
    check_selection_token(&input.snapshot, &selection)?;
    let current = capture_selection(&repo, &selection, true).await?;
    let valid = current.token == input.snapshot;
    let mut reply = json!({"valid":valid});
    if !valid && let Some(changes) = cached_changes(&repo, &input.snapshot, &current)? {
        let (paths, truncated) = bounded_paths(changes.iter().filter_map(|path| path.to_str()));
        reply["changed_paths"] = paths;
        reply["truncated"] = json!(truncated);
    }
    Ok(reply)
}

async fn matching(repo: &Repo, token: &str) -> Result<bool> {
    check_token(token)?;
    Ok(capture(repo).await?.token == token)
}

pub(super) async fn require(repo: &Repo, token: &str) -> Result<()> {
    if token.starts_with("v2:") {
        return Err(ToolError::InvalidParams(
            "Scoped snapshot is for review only; after staging and comparing the complete staged manifest, capture a new repo_snapshot with scope all and no paths for expected_snapshot",
        ));
    }
    if !matching(repo, token).await? {
        return Err(ToolError::InvalidParams(
            "Checkout snapshot changed; inspect and review affected changes, compare the staged manifest, then capture a new full repo_snapshot with scope all and no paths",
        ));
    }
    Ok(())
}

pub(super) async fn changed_since(repo: &Repo, token: &str) -> Result<Vec<PathBuf>> {
    check_token(token)?;
    let current = capture(repo).await?;
    if current.token == token {
        return Ok(Vec::new());
    }
    cached_changes(repo, token, &current)?.ok_or(ToolError::InvalidParams(
        "Snapshot manifest unavailable in this process; omit since_snapshot and review the current diff, then capture a new full repo_snapshot as a baseline for future changes",
    ))
}

fn cached_changes(repo: &Repo, token: &str, current: &State) -> Result<Option<Vec<PathBuf>>> {
    let cache = CACHE.lock().map_err(|_| unavailable())?;
    Ok(cache
        .iter()
        .find(|state| state.root == repo.0 && state.token == token)
        .map(|previous| changes(previous, current)))
}

fn changes(previous: &State, current: &State) -> Vec<PathBuf> {
    let changed = current
        .paths
        .iter()
        .filter(|(path, digest)| previous.paths.get(*path) != Some(*digest))
        .map(|(path, _)| PathBuf::from(path));
    let removed = previous
        .paths
        .keys()
        .filter(|path| !current.paths.contains_key(*path))
        .map(PathBuf::from);
    let mut paths: Vec<_> = changed.chain(removed).collect();
    paths.sort_unstable();
    paths
}

async fn inventory(repo: &Repo, selection: &Selection) -> Result<Value> {
    if selection.scope == Scope::Staged {
        let bytes = scoped_bytes(
            repo,
            &[
                "diff",
                "--cached",
                "--name-status",
                "--no-renames",
                "--no-ext-diff",
                "-z",
                "--",
            ],
            &selection.paths,
        )
        .await?;
        let raw = std::str::from_utf8(&bytes).map_err(|_| unavailable())?;
        return staged_inventory(raw);
    }
    let bytes = scoped_bytes(
        repo,
        &[
            "status",
            "--porcelain=v2",
            "--branch",
            "--no-ahead-behind",
            "--no-renames",
            "--ignore-submodules=all",
            "-uall",
            "-z",
            "--",
        ],
        &selection.paths,
    )
    .await?;
    let raw = std::str::from_utf8(&bytes).map_err(|_| unavailable())?;
    let mut result = super::status(raw);
    let (paths, truncated) = bounded_paths(
        raw.split_terminator('\0')
            .filter_map(status_path)
            .filter(|path| selection.includes(path)),
    );
    result["changed_paths"] = paths;
    result["truncated"] = json!(truncated);
    Ok(result)
}

fn staged_inventory(raw: &str) -> Result<Value> {
    let mut records = raw.split_terminator('\0');
    let mut paths = Vec::new();
    let mut conflicts = 0;
    while let Some(status) = records.next() {
        let path = records.next().ok_or_else(unavailable)?;
        conflicts += usize::from(status == "U");
        paths.push(path);
    }
    let count = paths.len();
    let (paths, truncated) = bounded_paths(paths.into_iter());
    Ok(
        json!({"status":{"changed":count,"staged":count - conflicts,"unstaged":0,"untracked":0,"conflicts":conflicts},"changed_paths":paths,"truncated":truncated}),
    )
}

fn status_path(record: &str) -> Option<&str> {
    match record.as_bytes().first()? {
        b'1' => record.splitn(9, ' ').nth(8),
        b'u' => record.splitn(11, ' ').nth(10),
        b'?' => record.strip_prefix("? "),
        _ => None,
    }
}

fn bounded_paths<'a>(paths: impl Iterator<Item = &'a str>) -> (Value, bool) {
    let mut result = Vec::new();
    let mut bytes = 0;
    for path in paths {
        let item = json!(path);
        bytes += item.to_string().len() + 1;
        if result.len() >= INVENTORY_LIMIT || bytes > PATH_OUTPUT_LIMIT {
            return (json!(result), true);
        }
        result.push(item);
    }
    (json!(result), false)
}

#[derive(PartialEq, Eq)]
struct Metadata {
    head: Vec<u8>,
    branch: Vec<u8>,
    tree: Vec<u8>,
    index: Vec<u8>,
    cached: Vec<u8>,
    untracked: Vec<u8>,
    replacements: Vec<u8>,
    merge_heads: Vec<u8>,
}

pub(super) async fn optional_metadata(repo: &Repo, args: &[&str]) -> Result<Vec<u8>> {
    tokio::time::timeout(Duration::from_secs(15), collect_optional(repo, args))
        .await
        .map_err(|_| ToolError::Timeout("Git snapshot metadata timed out; narrow snapshot paths or check repository responsiveness before retrying"))?
}

async fn collect_optional(repo: &Repo, args: &[&str]) -> Result<Vec<u8>> {
    let mut child = repo.command(args).spawn().map_err(|_| unavailable())?;
    let bytes = super::read_stdout(&mut child, METADATA_LIMIT).await?;
    if bytes.len() > METADATA_LIMIT {
        return Err(unavailable());
    }
    let status = child.wait().await.map_err(|_| unavailable())?;
    match (status.code(), bytes.is_empty()) {
        (Some(0), false) | (Some(1), true) => Ok(bytes),
        _ => Err(unavailable()),
    }
}

async fn metadata_bytes(repo: &Repo, args: &[&str]) -> Result<Vec<u8>> {
    let (bytes, truncated) = repo.run(args, &[], METADATA_LIMIT).await?;
    if truncated {
        return Err(unavailable());
    }
    Ok(bytes)
}

pub(super) async fn merge_heads(repo: &Repo) -> Result<Vec<u8>> {
    let dir = repo.read(&["rev-parse", "--absolute-git-dir"]).await?;
    let dir = PathBuf::from(git_line(dir.as_bytes())?);
    tokio::task::spawn_blocking(move || {
        match worktree_entry(&dir, Path::new("MERGE_HEAD"), 4096)? {
            Some(("100644" | "100755", bytes)) if !bytes.is_empty() => Ok(bytes),
            None => Ok(Vec::new()),
            _ => Err(ToolError::InvalidCheckout("Invalid MERGE_HEAD metadata")),
        }
    })
    .await
    .map_err(|_| unavailable())?
}

async fn metadata(repo: &Repo) -> Result<Metadata> {
    let (branch, head, index, cached, untracked, replacements, merge_heads) = tokio::try_join!(
        optional_metadata(repo, &["symbolic-ref", "-q", "HEAD"]),
        optional_metadata(repo, &["rev-parse", "--verify", "-q", "HEAD"]),
        metadata_bytes(repo, &["ls-files", "-v", "--stage", "-z"]),
        metadata_bytes(
            repo,
            &[
                "diff",
                "--cached",
                "--raw",
                "--no-abbrev",
                "--no-renames",
                "--no-ext-diff",
                "--ignore-submodules=none",
                "--ita-invisible-in-index",
                "-z",
                "--",
            ]
        ),
        metadata_bytes(repo, &["ls-files", "--others", "--exclude-standard", "-z"]),
        replacement_refs(repo),
        merge_heads(repo),
    )?;
    let tree = cached_head_tree(repo, &head, &branch, &replacements, &[]).await?;
    Ok(Metadata {
        head,
        branch,
        tree,
        index,
        cached,
        untracked,
        replacements,
        merge_heads,
    })
}

async fn replacement_refs(repo: &Repo) -> Result<Vec<u8>> {
    metadata_bytes(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/replace/",
        ],
    )
    .await
}

async fn cached_head_tree(
    repo: &Repo,
    head: &[u8],
    branch: &[u8],
    replacements: &[u8],
    paths: &[PathBuf],
) -> Result<Vec<u8>> {
    if head.is_empty() {
        return unborn_head_tree(repo, branch).await;
    }
    if !replacements.is_empty() {
        return read_head_tree(repo, head, paths, false).await;
    }
    if let Some(tree) = cached_tree(&repo.0, head, paths)? {
        return Ok(tree);
    }
    let tree = read_head_tree(repo, head, paths, true).await?;
    remember_tree(repo, head, paths, &tree)?;
    Ok(tree)
}

async fn read_head_tree(
    repo: &Repo,
    head: &[u8],
    paths: &[PathBuf],
    immutable: bool,
) -> Result<Vec<u8>> {
    let mut args = Vec::new();
    if immutable {
        args.push("--no-replace-objects");
    }
    args.extend(["ls-tree", "-r", "-z", git_line(head)?, "--"]);
    scoped_bytes(repo, &args, paths).await
}

fn remember_tree(repo: &Repo, head: &[u8], paths: &[PathBuf], tree: &[u8]) -> Result<()> {
    let mut cache = TREE_CACHE.lock().map_err(|_| unavailable())?;
    if cache.len() >= CACHE_LIMIT {
        cache.pop_front();
    }
    cache.push_back(TreeEntry {
        root: repo.0.clone(),
        head: head.to_vec(),
        paths: paths.to_vec(),
        tree: tree.to_vec(),
    });
    Ok(())
}

fn cached_tree(root: &Path, head: &[u8], paths: &[PathBuf]) -> Result<Option<Vec<u8>>> {
    let mut cache = TREE_CACHE.lock().map_err(|_| unavailable())?;
    let Some(index) = cache
        .iter()
        .position(|entry| entry.root == root && entry.head == head && entry.paths == paths)
    else {
        return Ok(None);
    };
    let entry = cache.remove(index).ok_or_else(unavailable)?;
    let tree = entry.tree.clone();
    cache.push_back(entry);
    Ok(Some(tree))
}

async fn unborn_head_tree(repo: &Repo, branch: &[u8]) -> Result<Vec<u8>> {
    let branch = git_line(branch)?;
    if !branch.starts_with("refs/heads/") {
        return Err(unavailable());
    }
    let matches = metadata_bytes(repo, &["for-each-ref", "--count=1", branch]).await?;
    if matches.is_empty() {
        Ok(Vec::new())
    } else {
        Err(unavailable())
    }
}

fn git_line(bytes: &[u8]) -> Result<&str> {
    let line = bytes.strip_suffix(b"\n").ok_or_else(unavailable)?;
    std::str::from_utf8(line).map_err(|_| unavailable())
}

pub(super) async fn capture(repo: &Repo) -> Result<State> {
    capture_selection(
        repo,
        &Selection {
            scope: Scope::All,
            paths: Vec::new(),
        },
        true,
    )
    .await
}

fn check_selection_token(token: &str, selection: &Selection) -> Result<()> {
    if selection.full() {
        return check_token(token);
    }
    let Some(encoded) = token.strip_prefix("v2:") else {
        return Err(ToolError::InvalidParams("Invalid snapshot token"));
    };
    if encoded.len() != 43 {
        return Err(ToolError::InvalidParams("Invalid snapshot token"));
    }
    let decoded = URL_SAFE_NO_PAD
        .decode(encoded)
        .map_err(|_| ToolError::InvalidParams("Invalid snapshot token"))?;
    if decoded.len() != 32 || URL_SAFE_NO_PAD.encode(&decoded) != encoded {
        return Err(ToolError::InvalidParams("Invalid snapshot token"));
    }
    Ok(())
}

async fn capture_selection(repo: &Repo, selection: &Selection, manifest: bool) -> Result<State> {
    let first = selection_metadata(repo, selection).await?;
    let root = repo.0.clone();
    let selection = Selection {
        scope: selection.scope,
        paths: selection.paths.clone(),
    };
    let (state, first, selection) = tokio::task::spawn_blocking(move || {
        let state = build_selection(&root, &first, &selection, manifest)?;
        Ok::<_, ToolError>((state, first, selection))
    })
    .await
    .map_err(|_| unavailable())??;
    if first != selection_metadata(repo, &selection).await? {
        return Err(ToolError::InvalidParams(
            "Checkout changed while capturing snapshot",
        ));
    }
    Ok(state)
}

async fn scoped_bytes(repo: &Repo, args: &[&str], paths: &[PathBuf]) -> Result<Vec<u8>> {
    let (bytes, truncated) = repo.run(args, paths, METADATA_LIMIT).await?;
    if truncated {
        return Err(unavailable());
    }
    Ok(bytes)
}

async fn selection_metadata(repo: &Repo, selection: &Selection) -> Result<Metadata> {
    if selection.full() {
        return metadata(repo).await;
    }
    let paths = &selection.paths;
    let index_paths = paths.as_slice();
    let (branch, head, index, cached, untracked, replacements, merge_heads) = tokio::try_join!(
        optional_metadata(repo, &["symbolic-ref", "-q", "HEAD"]),
        optional_metadata(repo, &["rev-parse", "--verify", "-q", "HEAD"]),
        scoped_bytes(
            repo,
            &["ls-files", "-v", "--stage", "-z", "--"],
            index_paths
        ),
        scoped_bytes(
            repo,
            &[
                "diff",
                "--cached",
                "--raw",
                "--no-abbrev",
                "--no-renames",
                "--no-ext-diff",
                "--ignore-submodules=none",
                "--ita-invisible-in-index",
                "-z",
                "--"
            ],
            index_paths
        ),
        scoped_untracked(repo, selection),
        replacement_refs(repo),
        merge_heads(repo),
    )?;
    let tree = cached_head_tree(repo, &head, &branch, &replacements, paths).await?;
    Ok(Metadata {
        head,
        branch,
        tree,
        index,
        cached,
        untracked,
        replacements,
        merge_heads,
    })
}

async fn scoped_untracked(repo: &Repo, selection: &Selection) -> Result<Vec<u8>> {
    if selection.scope == Scope::Staged {
        return Ok(Vec::new());
    }
    scoped_bytes(
        repo,
        &["ls-files", "--others", "--exclude-standard", "-z", "--"],
        &selection.paths,
    )
    .await
}

pub(super) async fn cursor_token(repo: &Repo) -> Result<String> {
    let selection = Selection::new(None, None)?;
    Ok(capture_selection(repo, &selection, false).await?.token)
}

#[derive(Clone, Default)]
struct Entry {
    hash: Sha256,
    worktree: bool,
}

struct HeadHashes {
    tree: Vec<u8>,
    entries: BTreeMap<String, Entry>,
}

static HEAD_HASH_CACHE: Mutex<VecDeque<HeadHashes>> = Mutex::new(VecDeque::new());

fn head_entries(data: &Metadata) -> Result<BTreeMap<String, Entry>> {
    let cacheable = !data.head.is_empty() && data.replacements.is_empty();
    if cacheable && let Some(entries) = cached_head_entries(&data.tree)? {
        return Ok(entries);
    }
    let mut entries = BTreeMap::new();
    add_records(&mut entries, &data.tree, b"head", false)?;
    if cacheable {
        remember_head_entries(&data.tree, &entries)?;
    }
    Ok(entries)
}

fn cached_head_entries(tree: &[u8]) -> Result<Option<BTreeMap<String, Entry>>> {
    let mut cache = HEAD_HASH_CACHE.lock().map_err(|_| unavailable())?;
    let Some(index) = cache.iter().position(|entry| entry.tree == tree) else {
        return Ok(None);
    };
    let entry = cache.remove(index).ok_or_else(unavailable)?;
    let hashes = entry.entries.clone();
    cache.push_back(entry);
    Ok(Some(hashes))
}

fn remember_head_entries(tree: &[u8], entries: &BTreeMap<String, Entry>) -> Result<()> {
    let mut cache = HEAD_HASH_CACHE.lock().map_err(|_| unavailable())?;
    if cache.len() >= CACHE_LIMIT {
        cache.pop_front();
    }
    cache.push_back(HeadHashes {
        tree: tree.to_vec(),
        entries: entries.clone(),
    });
    Ok(())
}

fn entries(data: &Metadata) -> Result<BTreeMap<String, Entry>> {
    let mut entries = head_entries(data)?;
    add_records(&mut entries, &data.index, b"index", true)?;
    add_records(&mut entries, &data.untracked, b"untracked", true)?;
    Ok(entries)
}

fn add_records(
    entries: &mut BTreeMap<String, Entry>,
    bytes: &[u8],
    layer: &[u8],
    worktree: bool,
) -> Result<()> {
    let records = std::str::from_utf8(bytes)
        .map_err(|_| ToolError::InvalidParams("Snapshots require UTF-8 paths"))?;
    for record in records.split_terminator('\0') {
        let (descriptor, path) = if layer == b"untracked" {
            ("", record)
        } else {
            record.split_once('\t').ok_or_else(unavailable)?
        };
        check_path(path)?;
        let entry = entries.entry(path.to_owned()).or_default();
        framed(&mut entry.hash, layer);
        framed(&mut entry.hash, descriptor.as_bytes());
        entry.worktree |= worktree;
    }
    Ok(())
}

fn check_path(path: &str) -> Result<()> {
    if path.is_empty()
        || path.ends_with('/')
        || Path::new(path).components().any(
            |part| !matches!(part, Component::Normal(name) if !name.eq_ignore_ascii_case(".git")),
        )
    {
        return Err(unavailable());
    }
    Ok(())
}

#[cfg(unix)]
fn build_selection(
    root: &Path,
    data: &Metadata,
    selection: &Selection,
    manifest: bool,
) -> Result<State> {
    let root_fd = worktree::open_root(root)?;
    let mut hash = build_selection_hash(root, data, selection, manifest);
    let mut remaining = CONTENT_LIMIT;
    let mut paths = BTreeMap::new();
    for (path, mut entry) in entries(data)? {
        if !selection.includes(&path) {
            continue;
        }
        let digest = selection_entry_hash(&root_fd, &path, &mut entry, selection, &mut remaining)?;
        framed(&mut hash, path.as_bytes());
        framed(&mut hash, &digest);
        if manifest {
            paths.insert(path, hex(&digest));
        }
    }
    Ok(State {
        root: root.to_owned(),
        token: selection_token(selection, &hash.finalize()),
        paths,
    })
}

#[cfg(unix)]
fn build_selection_hash(
    root: &Path,
    data: &Metadata,
    selection: &Selection,
    manifest: bool,
) -> Sha256 {
    let mut hash = selection_hash(root, data, selection);
    if !manifest {
        framed(&mut hash, &data.replacements);
    }
    hash
}

#[cfg(unix)]
fn selection_entry_hash(
    root_fd: impl std::os::fd::AsFd,
    path: &str,
    entry: &mut Entry,
    selection: &Selection,
    remaining: &mut u64,
) -> Result<[u8; 32]> {
    if entry.worktree && selection.scope == Scope::All {
        framed(
            &mut entry.hash,
            &worktree::read(root_fd, Path::new(path), remaining)?,
        );
    }
    Ok(entry.hash.clone().finalize().into())
}

#[cfg(unix)]
fn selection_token(selection: &Selection, digest: &[u8]) -> String {
    if selection.full() {
        format!("v1:{}", hex(digest))
    } else {
        format!("v2:{}", URL_SAFE_NO_PAD.encode(digest))
    }
}

#[cfg(unix)]
fn selection_hash(root: &Path, data: &Metadata, selection: &Selection) -> Sha256 {
    let mut hash = Sha256::new();
    framed(
        &mut hash,
        if selection.full() {
            b"git-mcp snapshot v1"
        } else {
            b"git-mcp snapshot v2"
        },
    );
    if !selection.full() {
        framed(
            &mut hash,
            if selection.scope == Scope::Staged {
                b"staged"
            } else {
                b"all"
            },
        );
        for path in &selection.paths {
            framed(&mut hash, path.as_os_str().as_encoded_bytes());
        }
    }
    framed(&mut hash, root.as_os_str().as_encoded_bytes());
    framed(&mut hash, &data.head);
    framed(&mut hash, &data.branch);
    framed(&mut hash, &data.cached);
    if !data.merge_heads.is_empty() {
        framed(&mut hash, b"merge-heads");
        framed(&mut hash, &data.merge_heads);
    }
    if selection.scope == Scope::Staged {
        framed(&mut hash, &data.index);
    }
    hash
}

#[cfg(unix)]
fn hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut result = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        result.push(char::from(HEX[usize::from(byte >> 4)]));
        result.push(char::from(HEX[usize::from(byte & 15)]));
    }
    result
}

#[cfg(not(unix))]
fn build_selection(
    _root: &Path,
    _data: &Metadata,
    _selection: &Selection,
    _manifest: bool,
) -> Result<State> {
    Err(ToolError::InternalError(
        "Checkout snapshots require Unix file access",
    ))
}

pub(super) fn worktree_blob(root: &Path, path: &Path, max_bytes: u64) -> Result<Option<Vec<u8>>> {
    Ok(worktree_entry(root, path, max_bytes)?.map(|(_, bytes)| bytes))
}

#[cfg(unix)]
pub(super) fn worktree_entry(
    root: &Path,
    path: &Path,
    max_bytes: u64,
) -> Result<Option<(&'static str, Vec<u8>)>> {
    check_path(path.to_str().ok_or_else(unavailable)?)?;
    worktree::blob(worktree::open_root(root)?, path, max_bytes)
}

#[cfg(not(unix))]
pub(super) fn worktree_entry(
    _root: &Path,
    _path: &Path,
    _max_bytes: u64,
) -> Result<Option<(&'static str, Vec<u8>)>> {
    Err(ToolError::InternalError(
        "Checkout snapshots require Unix file access",
    ))
}

#[cfg(unix)]
mod worktree {
    use super::{Digest, Result, Sha256, ToolError, framed, unavailable};
    use rustix::{
        fd::{BorrowedFd, OwnedFd},
        fs::{AtFlags, FileType, Mode, OFlags, open, openat, readlinkat, statat},
        io::Errno,
    };
    use std::{ffi::OsStr, fs::File, io::Read, os::fd::AsFd, path::Path};

    pub(super) fn open_root(root: &Path) -> Result<OwnedFd> {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW;
        open(root, flags, Mode::empty()).map_err(|_| unavailable())
    }

    pub(super) fn read(dir: impl AsFd, path: &Path, remaining: &mut u64) -> Result<[u8; 32]> {
        let digest = visit_leaf(dir, path, |dir, name| leaf(dir, name, remaining))?;
        Ok(digest.unwrap_or_else(|| Sha256::digest(b"missing").into()))
    }

    fn visit_leaf<T>(
        dir: impl AsFd,
        path: &Path,
        visit: impl FnOnce(BorrowedFd<'_>, &OsStr) -> Result<Option<T>>,
    ) -> Result<Option<T>> {
        let mut names = path.iter();
        let name = names.next().ok_or_else(unavailable)?;
        let rest = names.as_path();
        if rest.as_os_str().is_empty() {
            return visit(dir.as_fd(), name);
        }
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW;
        match openat(dir, name, flags, Mode::empty()) {
            Ok(child) => visit_leaf(child, rest, visit),
            Err(Errno::NOENT) => Ok(None),
            Err(_) => Err(unavailable()),
        }
    }

    pub(super) fn blob(
        dir: impl AsFd,
        path: &Path,
        max_bytes: u64,
    ) -> Result<Option<(&'static str, Vec<u8>)>> {
        visit_leaf(dir, path, |dir, name| blob_leaf(dir, name, max_bytes))
    }

    fn stat_leaf(dir: BorrowedFd<'_>, name: &OsStr) -> Result<Option<rustix::fs::Stat>> {
        match statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) => Ok(Some(stat)),
            Err(Errno::NOENT) => Ok(None),
            Err(_) => Err(unavailable()),
        }
    }

    fn blob_leaf(
        dir: BorrowedFd<'_>,
        name: &OsStr,
        max_bytes: u64,
    ) -> Result<Option<(&'static str, Vec<u8>)>> {
        let Some(stat) = stat_leaf(dir, name)? else {
            return Ok(None);
        };
        let kind = FileType::from_raw_mode(stat.st_mode);
        let bytes = blob_bytes(dir, name, kind, max_bytes)?;
        if bytes.len() as u64 > max_bytes {
            return Err(ToolError::InvalidParams(
                "Snapshot file exceeds content limit",
            ));
        }
        Ok(Some((blob_mode(kind, stat.st_mode & 0o100 != 0), bytes)))
    }

    fn blob_mode(kind: FileType, executable: bool) -> &'static str {
        match kind {
            FileType::Symlink => "120000",
            _ if executable => "100755",
            _ => "100644",
        }
    }

    fn blob_bytes(
        dir: BorrowedFd<'_>,
        name: &OsStr,
        kind: FileType,
        mut max_bytes: u64,
    ) -> Result<Vec<u8>> {
        match kind {
            FileType::RegularFile => {
                let mut bytes = Vec::new();
                copy_regular(dir, name, &mut max_bytes, &mut bytes)?;
                Ok(bytes)
            }
            FileType::Symlink => Ok(link_target(dir, name)?.into_bytes()),
            _ => Err(unsupported()),
        }
    }

    fn unsupported() -> ToolError {
        ToolError::InvalidParams("Snapshot contains an unsupported file type")
    }

    fn link_target(dir: BorrowedFd<'_>, name: &OsStr) -> Result<std::ffi::CString> {
        readlinkat(dir, name, Vec::new()).map_err(|_| unavailable())
    }

    fn leaf(dir: BorrowedFd<'_>, name: &OsStr, remaining: &mut u64) -> Result<Option<[u8; 32]>> {
        let Some(stat) = stat_leaf(dir, name)? else {
            return Ok(None);
        };
        let mut hash = Sha256::new();
        hash.update(stat.st_mode.to_be_bytes());
        hash_leaf(
            dir,
            name,
            FileType::from_raw_mode(stat.st_mode),
            remaining,
            &mut hash,
        )?;
        Ok(Some(hash.finalize().into()))
    }

    fn hash_leaf(
        dir: BorrowedFd<'_>,
        name: &OsStr,
        kind: FileType,
        remaining: &mut u64,
        hash: &mut Sha256,
    ) -> Result<()> {
        match kind {
            FileType::RegularFile => copy_regular(dir, name, remaining, &mut HashWriter(hash)),
            FileType::Symlink => {
                framed(hash, link_target(dir, name)?.as_bytes());
                Ok(())
            }
            _ => Err(unsupported()),
        }
    }

    fn open_regular(
        dir: BorrowedFd<'_>,
        name: &OsStr,
        limit: u64,
    ) -> Result<(File, std::fs::Metadata)> {
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK;
        let fd = openat(dir, name, flags, Mode::empty()).map_err(|_| unavailable())?;
        let file = File::from(fd);
        let info = file.metadata().map_err(|_| unavailable())?;
        if !info.is_file() || info.len() > limit {
            return Err(ToolError::InvalidParams(
                "Snapshot exceeds content limit or file replaced",
            ));
        }
        Ok((file, info))
    }

    fn copy_regular(
        dir: BorrowedFd<'_>,
        name: &OsStr,
        remaining: &mut u64,
        output: &mut impl std::io::Write,
    ) -> Result<()> {
        let (mut file, before) = open_regular(dir, name, *remaining)?;
        let count = std::io::copy(&mut (&mut file).take(remaining.saturating_add(1)), output)
            .map_err(|_| unavailable())?;
        let after = file.metadata().map_err(|_| unavailable())?;
        verify_read(&before, &after, count)?;
        *remaining -= count;
        Ok(())
    }

    fn verify_read(
        before: &std::fs::Metadata,
        after: &std::fs::Metadata,
        count: u64,
    ) -> Result<()> {
        if count != before.len()
            || before.len() != after.len()
            || before.modified().ok() != after.modified().ok()
        {
            return Err(unavailable());
        }
        Ok(())
    }

    struct HashWriter<'a>(&'a mut Sha256);

    impl std::io::Write for HashWriter<'_> {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            self.0.update(data);
            Ok(data.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
}
