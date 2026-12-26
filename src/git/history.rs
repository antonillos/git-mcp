use super::{Repo, Result, ToolError, output_limit, validate_paths};
use rmcp::schemars::{self, JsonSchema};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Log {
    directory: PathBuf,
    #[serde(rename = "ref")]
    revision: Option<String>,
    path: Option<PathBuf>,
    limit: Option<usize>,
    max_bytes: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Show {
    directory: PathBuf,
    #[serde(rename = "ref")]
    revision: String,
    path: Option<PathBuf>,
    start_line: Option<usize>,
    end_line: Option<usize>,
    max_bytes: Option<usize>,
    offset_bytes: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Blame {
    directory: PathBuf,
    #[serde(rename = "ref")]
    revision: Option<String>,
    path: PathBuf,
    start_line: Option<usize>,
    end_line: Option<usize>,
    max_bytes: Option<usize>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Worktrees {
    directory: PathBuf,
    max_bytes: Option<usize>,
    #[serde(default)]
    summary: bool,
}

type Cache = VecDeque<(String, Vec<u8>)>;
static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();

fn cache_get(key: &str) -> Option<Vec<u8>> {
    let mut cache = CACHE.get_or_init(Default::default).lock().ok()?;
    let index = cache.iter().position(|(k, _)| k == key)?;
    let entry = cache.remove(index)?;
    let result = entry.1.clone();
    cache.push_back(entry);
    Some(result)
}

fn cache_put(key: String, value: Vec<u8>) {
    if let Ok(mut cache) = CACHE.get_or_init(Default::default).lock() {
        if let Some(index) = cache.iter().position(|(k, _)| k == &key) {
            cache.remove(index);
        }
        if cache.len() >= 32 {
            cache.pop_front();
        }
        cache.push_back((key, value));
    }
}

async fn immutable(
    repo: &Repo,
    args: &[&str],
    paths: &[PathBuf],
    limit: usize,
) -> Result<(Vec<u8>, bool)> {
    let key = format!("{:?}:{:?}:{:?}:{limit}", repo.0, args, paths);
    if let Some(bytes) = cache_get(&key) {
        return Ok((bytes, false));
    }
    let (bytes, truncated) = repo.run(args, paths, limit).await?;
    if !truncated && bytes.len() <= 65536 {
        cache_put(key, bytes.clone());
    }
    Ok((bytes, truncated))
}

fn path_list(path: Option<PathBuf>) -> Result<Vec<PathBuf>> {
    let paths: Vec<_> = path.into_iter().collect();
    validate_paths(&paths)?;
    Ok(paths)
}

fn range(start: Option<usize>, end: Option<usize>) -> Result<(usize, usize)> {
    let start = start.unwrap_or(1);
    let end = end.unwrap_or(start.saturating_add(999));
    if start == 0 || end < start || end - start >= 1000 {
        return Err(ToolError::InvalidParams(
            "Line range must contain 1..1000 lines",
        ));
    }
    Ok((start, end))
}

fn response(mut bytes: Vec<u8>, truncated: bool) -> Result<Value> {
    if truncated {
        super::trim_incomplete_utf8(&mut bytes)?;
    }
    let output = std::str::from_utf8(&bytes)
        .map_err(|_| ToolError::InvalidParams("Output contains non-UTF-8 bytes"))?;
    Ok(json!({"output":output,"bytes":bytes.len(),"truncated":truncated}))
}

pub async fn log(roots: &[PathBuf], input: Log) -> Result<Value> {
    let paths = path_list(input.path)?;
    let max = output_limit(input.max_bytes, &paths, false)?;
    let limit = input.limit.unwrap_or(20);
    if !(1..=100).contains(&limit) {
        return Err(ToolError::InvalidParams("limit must be 1..100"));
    }
    let repo = Repo::open(roots, &input.directory).await?;
    let oid = repo
        .resolve(input.revision.as_deref().unwrap_or("HEAD"))
        .await?;
    let count = format!("--max-count={limit}");
    let args = [
        "log",
        "--no-color",
        "--no-decorate",
        "--format=%H%x09%aI%x09%an%x09%s",
        &count,
        &oid,
        "--",
    ];
    let (bytes, truncated) = immutable(&repo, &args, &paths, max).await?;
    response(bytes, truncated)
}

pub async fn show(roots: &[PathBuf], input: Show) -> Result<Value> {
    let paths = path_list(input.path.clone())?;
    let max = output_limit(input.max_bytes, &paths, true)?;
    let repo = Repo::open(roots, &input.directory).await?;
    let oid = repo.resolve(&input.revision).await?;
    if let Some(path) = paths.first() {
        if input.offset_bytes.is_some() {
            return Err(ToolError::InvalidParams(
                "offset_bytes requires commit patch",
            ));
        }
        return show_file(&repo, &oid, path, input.start_line, input.end_line, max).await;
    }
    show_patch(&repo, &oid, &input, max).await
}

async fn show_patch(repo: &Repo, oid: &str, input: &Show, max: usize) -> Result<Value> {
    if input.start_line.is_some() || input.end_line.is_some() {
        return Err(ToolError::InvalidParams("Line range requires a path"));
    }
    let offset = input.offset_bytes.unwrap_or(0);
    if offset > usize::MAX - max {
        return Err(ToolError::InvalidParams("offset_bytes is too large"));
    }
    let args = [
        "show",
        "--format=fuller",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--no-renames",
        oid,
        "--",
    ];
    let (bytes, truncated) = repo.page(&args, &[], offset, max).await?;
    let output = std::str::from_utf8(&bytes)
        .map_err(|_| ToolError::InvalidParams("Output contains non-UTF-8 bytes"))?;
    Ok(
        json!({"output":output,"bytes":bytes.len(),"truncated":truncated,"next_offset":truncated.then_some(offset + bytes.len())}),
    )
}

async fn show_file(
    repo: &Repo,
    oid: &str,
    path: &Path,
    start: Option<usize>,
    end: Option<usize>,
    max: usize,
) -> Result<Value> {
    let (start, end) = range(start, end)?;
    let bytes = blob(repo, oid, path).await?;
    select_lines(&bytes, start, end, max)
}

async fn blob(repo: &Repo, oid: &str, path: &Path) -> Result<Vec<u8>> {
    let path = path
        .to_str()
        .ok_or(ToolError::InvalidParams("Expected UTF-8 path"))?;
    let spec = format!("{oid}:{path}");
    let (bytes, truncated) = immutable(repo, &["cat-file", "blob", &spec], &[], 4_194_304).await?;
    if truncated {
        return Err(ToolError::InvalidParams("File exceeds 4 MiB"));
    }
    Ok(bytes)
}

fn select_lines(bytes: &[u8], start: usize, end: usize, max: usize) -> Result<Value> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| ToolError::InvalidParams("File contains non-UTF-8 bytes"))?;
    let mut lines = text.split_inclusive('\n').skip(start - 1);
    let selected: String = lines.by_ref().take(end - start + 1).collect();
    let has_more = lines.next().is_some();
    let mut bytes = selected.into_bytes();
    let truncated = bytes.len() > max;
    bytes.truncate(max);
    let mut result = response(bytes, truncated)?;
    result["has_more_lines"] = json!(has_more);
    Ok(result)
}

pub async fn blame(roots: &[PathBuf], input: Blame) -> Result<Value> {
    let paths = path_list(Some(input.path))?;
    let max = output_limit(input.max_bytes, &paths, false)?;
    let (start, end) = range(input.start_line, input.end_line)?;
    let repo = Repo::open(roots, &input.directory).await?;
    let oid = repo
        .resolve(input.revision.as_deref().unwrap_or("HEAD"))
        .await?;
    let lines = blame_range(&repo, &oid, &paths[0], start, end).await?;
    blame_output(&repo, &oid, &paths, lines, max).await
}

async fn blame_output(
    repo: &Repo,
    oid: &str,
    paths: &[PathBuf],
    lines: Option<String>,
    max: usize,
) -> Result<Value> {
    let Some(lines) = lines else {
        return response(Vec::new(), false);
    };
    let args = ["blame", "--date=short", "-L", &lines, oid, "--"];
    let (bytes, truncated) = immutable(repo, &args, paths, max).await?;
    response(bytes, truncated)
}

async fn blame_range(
    repo: &Repo,
    oid: &str,
    path: &Path,
    start: usize,
    end: usize,
) -> Result<Option<String>> {
    let bytes = blob(repo, oid, path).await?;
    let count = bytes.split_inclusive(|byte| *byte == b'\n').count();
    if count == 0 {
        return Ok(None);
    }
    if start > count {
        return Err(ToolError::InvalidParams("Start line exceeds file length"));
    }
    Ok(Some(format!("{start},{}", end.min(count))))
}

pub async fn worktrees(roots: &[PathBuf], input: Worktrees) -> Result<Value> {
    let max = output_limit(input.max_bytes, &[], false)?;
    let repo = Repo::open(roots, &input.directory).await?;
    let raw = repo
        .read(&["worktree", "list", "--porcelain", "-z"])
        .await?;
    collect_worktrees(roots, &raw, input.summary, max).await
}

async fn collect_worktrees(
    roots: &[PathBuf],
    raw: &str,
    summary: bool,
    max: usize,
) -> Result<Value> {
    let mut entries = Vec::new();
    let mut used = 2usize;
    for record in raw.split("\0\0") {
        let Some((item, size)) = prepare_worktree(roots, record, summary).await? else {
            continue;
        };
        let next = used
            .saturating_add(size)
            .saturating_add(usize::from(!entries.is_empty()));
        if next > max {
            return Ok(json!({"worktrees":entries,"truncated":true}));
        }
        used = next;
        entries.push(item);
    }
    Ok(json!({"worktrees":entries,"truncated":false}))
}

async fn prepare_worktree(
    roots: &[PathBuf],
    record: &str,
    summary: bool,
) -> Result<Option<(Value, usize)>> {
    let Some((path, mut item)) = worktree_entry(roots, record) else {
        return Ok(None);
    };
    if summary {
        item["status"] = worktree_status(roots, &path).await?;
    }
    let size = serde_json::to_vec(&item)
        .map_err(|_| ToolError::InternalError("Could not encode worktree"))?
        .len();
    Ok(Some((item, size)))
}

fn worktree_entry(roots: &[PathBuf], record: &str) -> Option<(PathBuf, Value)> {
    let fields: Vec<_> = record.split('\0').collect();
    let path = fields
        .iter()
        .find_map(|field| field.strip_prefix("worktree "))?;
    let path = Path::new(path).canonicalize().ok()?;
    if !roots.iter().any(|root| path.starts_with(root)) {
        return None;
    }
    let item = json!({
        "directory":path,
        "head":fields.iter().find_map(|field| field.strip_prefix("HEAD ")),
        "branch":fields.iter().find_map(|field| field.strip_prefix("branch ")),
        "detached":fields.contains(&"detached"),
        "locked":has_flag(&fields, "locked"),
        "prunable":has_flag(&fields, "prunable")
    });
    Some((path, item))
}

fn has_flag(fields: &[&str], flag: &str) -> bool {
    fields
        .iter()
        .any(|field| field.split(' ').next() == Some(flag))
}

async fn worktree_status(roots: &[PathBuf], path: &Path) -> Result<Value> {
    let checkout = Repo::open(roots, path).await?;
    let status = checkout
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
    Ok(super::status(&status)["status"].clone())
}
