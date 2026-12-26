use super::{Repo, Result, ToolError};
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
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Validate {
    directory: PathBuf,
    snapshot: String,
}

pub(super) struct State {
    root: PathBuf,
    pub(super) token: String,
    pub(super) paths: BTreeMap<String, String>,
}

static CACHE: Mutex<VecDeque<State>> = Mutex::new(VecDeque::new());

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
    let state = capture(&repo).await?;
    let mut reply = if input.token_only == Some(true) {
        json!({})
    } else {
        inventory(&repo).await?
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
    check_token(&input.snapshot)?;
    let current = capture(&repo).await?;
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
    if !matching(repo, token).await? {
        return Err(ToolError::InvalidParams(
            "Checkout snapshot changed; inspect it again",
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
        "Snapshot manifest unavailable; refresh with repo_snapshot",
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

async fn inventory(repo: &Repo) -> Result<Value> {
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
    let mut result = super::status(&raw);
    let (paths, truncated) = bounded_paths(raw.split_terminator('\0').filter_map(status_path));
    result["changed_paths"] = paths;
    result["truncated"] = json!(truncated);
    Ok(result)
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
}

async fn optional_metadata(repo: &Repo, args: &[&str]) -> Result<Vec<u8>> {
    tokio::time::timeout(Duration::from_secs(15), collect_optional(repo, args))
        .await
        .map_err(|_| ToolError::Timeout("Snapshot metadata timed out"))?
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

async fn metadata(repo: &Repo) -> Result<Metadata> {
    let (branch, head, index, cached, untracked) = tokio::try_join!(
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
    )?;
    let tree = head_tree(repo, &head, &branch).await?;
    Ok(Metadata {
        head,
        branch,
        tree,
        index,
        cached,
        untracked,
    })
}

async fn head_tree(repo: &Repo, head: &[u8], branch: &[u8]) -> Result<Vec<u8>> {
    if head.is_empty() {
        let branch = git_line(branch)?;
        if !branch.starts_with("refs/heads/") {
            return Err(unavailable());
        }
        let matches = metadata_bytes(repo, &["for-each-ref", "--count=1", branch]).await?;
        return if matches.is_empty() {
            Ok(Vec::new())
        } else {
            Err(unavailable())
        };
    }
    metadata_bytes(repo, &["ls-tree", "-r", "-z", git_line(head)?]).await
}

fn git_line(bytes: &[u8]) -> Result<&str> {
    let line = bytes.strip_suffix(b"\n").ok_or_else(unavailable)?;
    std::str::from_utf8(line).map_err(|_| unavailable())
}

pub(super) async fn capture(repo: &Repo) -> Result<State> {
    let first = metadata(repo).await?;
    let root = repo.0.clone();
    let (state, first) = tokio::task::spawn_blocking(move || {
        let state = build(&root, &first)?;
        Ok::<_, ToolError>((state, first))
    })
    .await
    .map_err(|_| unavailable())??;
    if first != metadata(repo).await? {
        return Err(ToolError::InvalidParams(
            "Checkout changed while capturing snapshot",
        ));
    }
    Ok(state)
}

#[derive(Default)]
struct Entry {
    hash: Sha256,
    worktree: bool,
}

fn entries(data: &Metadata) -> Result<BTreeMap<&str, Entry>> {
    let mut entries = BTreeMap::new();
    add_records(&mut entries, &data.tree, b"head", false)?;
    add_records(&mut entries, &data.index, b"index", true)?;
    add_records(&mut entries, &data.untracked, b"untracked", true)?;
    Ok(entries)
}

fn add_records<'a>(
    entries: &mut BTreeMap<&'a str, Entry>,
    bytes: &'a [u8],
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
        let entry = entries.entry(path).or_default();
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
fn build(root: &Path, data: &Metadata) -> Result<State> {
    let root_fd = worktree::open_root(root)?;
    let mut hash = Sha256::new();
    framed(&mut hash, b"git-mcp snapshot v1");
    framed(&mut hash, root.as_os_str().as_encoded_bytes());
    framed(&mut hash, &data.head);
    framed(&mut hash, &data.branch);
    framed(&mut hash, &data.cached);
    let mut remaining = CONTENT_LIMIT;
    let mut paths = BTreeMap::new();
    for (path, mut entry) in entries(data)? {
        if entry.worktree {
            framed(
                &mut entry.hash,
                &worktree::read(&root_fd, Path::new(path), &mut remaining)?,
            );
        }
        let digest = entry.hash.finalize();
        framed(&mut hash, path.as_bytes());
        framed(&mut hash, &digest);
        paths.insert(path.to_owned(), hex(&digest));
    }
    Ok(State {
        root: root.to_owned(),
        token: format!("v1:{}", hex(&hash.finalize())),
        paths,
    })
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
fn build(_root: &Path, _data: &Metadata) -> Result<State> {
    Err(ToolError::InternalError(
        "Checkout snapshots require Unix file access",
    ))
}

pub(super) fn worktree_blob(root: &Path, path: &Path, max_bytes: u64) -> Result<Option<Vec<u8>>> {
    worktree_path(root, path, max_bytes)
}

#[cfg(unix)]
fn worktree_path(root: &Path, path: &Path, max_bytes: u64) -> Result<Option<Vec<u8>>> {
    check_path(path.to_str().ok_or_else(unavailable)?)?;
    worktree::blob(worktree::open_root(root)?, path, max_bytes)
}

#[cfg(not(unix))]
fn worktree_path(_root: &Path, _path: &Path, _max_bytes: u64) -> Result<Option<Vec<u8>>> {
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

    pub(super) fn blob(dir: impl AsFd, path: &Path, max_bytes: u64) -> Result<Option<Vec<u8>>> {
        visit_leaf(dir, path, |dir, name| blob_leaf(dir, name, max_bytes))
    }

    fn stat_leaf(dir: BorrowedFd<'_>, name: &OsStr) -> Result<Option<rustix::fs::Stat>> {
        match statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) => Ok(Some(stat)),
            Err(Errno::NOENT) => Ok(None),
            Err(_) => Err(unavailable()),
        }
    }

    fn blob_leaf(dir: BorrowedFd<'_>, name: &OsStr, max_bytes: u64) -> Result<Option<Vec<u8>>> {
        let Some(stat) = stat_leaf(dir, name)? else {
            return Ok(None);
        };
        let bytes = blob_bytes(dir, name, FileType::from_raw_mode(stat.st_mode), max_bytes)?;
        if bytes.len() as u64 > max_bytes {
            return Err(ToolError::InvalidParams(
                "Snapshot file exceeds content limit",
            ));
        }
        Ok(Some(bytes))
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
