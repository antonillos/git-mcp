use super::{
    Diff, Format, Mode, Repo, Result, ToolError, comparison, diff_args, diff_formats, diff_paths,
    output_limit, snapshot,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{VecDeque, hash_map::RandomState},
    hash::BuildHasher,
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;

const CONTENT_LIMIT: usize = 4 * 1024 * 1024;
const CACHE_LIMIT: usize = 8;
const TTL: Duration = Duration::from_secs(120);
static CACHE: Mutex<VecDeque<Arc<Entry>>> = Mutex::new(VecDeque::new());
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
static PROCESS_NONCE: LazyLock<u64> = LazyLock::new(|| RandomState::new().hash_one(()));
static GENERATION: Semaphore = Semaphore::const_new(2);

struct Entry {
    id: u64,
    created: Instant,
    directory: PathBuf,
    state: Source,
    mode: Mode,
    base: Option<String>,
    content: Content,
}

enum Content {
    Patch(String),
    Manifest(Vec<Value>),
}

#[derive(PartialEq, Eq)]
struct Source {
    token: String,
    config: [u8; 32],
    target: Option<String>,
}

impl Source {
    async fn read(repo: &Repo, mode: Mode, base: Option<String>) -> Result<Self> {
        let (state, config, target) = tokio::try_join!(
            snapshot::cursor_token(repo),
            read_config(repo),
            comparison(repo, mode, base),
        )?;
        Ok(Self {
            token: state,
            config,
            target,
        })
    }
}

async fn read_config(repo: &Repo) -> Result<[u8; 32]> {
    let (bytes, truncated) = repo
        .run(
            &["config", "--null", "--list", "--includes"],
            &[],
            CONTENT_LIMIT,
        )
        .await?;
    if truncated {
        return Err(ToolError::InvalidParams(
            "Git configuration exceeds cursor limit",
        ));
    }
    Ok(Sha256::digest(bytes).into())
}

pub(super) fn validate_continuation(d: &Diff) -> Result<usize> {
    let selectors = [
        d.mode.is_some(),
        d.base.is_some(),
        d.format.is_some(),
        d.paths.is_some(),
        d.since_snapshot.is_some(),
        d.paginate.is_some(),
        d.offset_bytes.is_some(),
    ];
    if selectors.contains(&true) {
        return Err(ToolError::InvalidParams(
            "Use only directory, cursor and optional max_bytes to continue a cursor",
        ));
    }
    output_limit(
        d.max_bytes,
        &[],
        "; use the same cursor with a supported max_bytes",
    )
}

pub(super) async fn start(repo: &Repo, d: Diff, limit: usize) -> Result<Value> {
    let _permit = GENERATION.try_acquire().map_err(|_| {
        ToolError::InvalidParams("Too many concurrent paginated diffs; retry shortly")
    })?;
    Entry::capture(repo, d).await?.first_page(limit)
}

async fn generate(
    repo: &Repo,
    target: Option<&str>,
    paths: Option<Vec<PathBuf>>,
    format: Format,
) -> Result<Content> {
    if matches!(format, Format::Manifest) {
        return Ok(Content::Manifest(
            generate_manifest(repo, target, paths).await?,
        ));
    }
    let Some(paths) = paths else {
        return Ok(Content::Patch(String::new()));
    };
    let (bytes, truncated) = repo
        .run(&diff_args(target, Format::Patch), &paths, CONTENT_LIMIT)
        .await?;
    if truncated {
        return Err(ToolError::InvalidParams(
            "Patch exceeds cursor cache limit (4 MiB); narrow paths or use offset_bytes",
        ));
    }
    String::from_utf8(bytes)
        .map(Content::Patch)
        .map_err(|_| ToolError::InvalidParams("Diff contains non-UTF-8 bytes; narrow paths"))
}

async fn generate_manifest(
    repo: &Repo,
    target: Option<&str>,
    paths: Option<Vec<PathBuf>>,
) -> Result<Vec<Value>> {
    let Some(paths) = paths else {
        return Ok(Vec::new());
    };
    let args = diff_args(target, Format::Manifest);
    let (rows, _, truncated) =
        diff_formats::manifest_rows(repo, &args, &paths, CONTENT_LIMIT).await?;
    if truncated {
        return Err(ToolError::InvalidParams(
            "Manifest exceeds cursor cache limit (4 MiB); narrow paths",
        ));
    }
    Ok(rows)
}

fn stale() -> ToolError {
    ToolError::InvalidParams("Diff cursor is stale; start a new paginated diff")
}

async fn require_current(
    repo: &Repo,
    mode: Mode,
    base: Option<String>,
    expected: &Source,
) -> Result<()> {
    let actual = Source::read(repo, mode, base).await.map_err(|error| {
        if matches!(error, ToolError::Timeout(_)) {
            return error;
        }
        stale()
    })?;
    if actual != *expected {
        return Err(stale());
    }
    Ok(())
}

pub(super) async fn resume(repo: &Repo, cursor: &str, limit: usize) -> Result<Value> {
    let (id, offset) = parse_cursor(cursor)?;
    let entry = lookup(id, &repo.0)?;
    require_current(repo, entry.mode, entry.base.clone(), &entry.state).await?;
    if entry.created.elapsed() >= TTL {
        return Err(stale());
    }
    Ok(entry.page(offset, limit)?.0)
}

fn parse_cursor(cursor: &str) -> Result<(u64, usize)> {
    let (nonce, position) = cursor.split_once(':').ok_or_else(stale)?;
    if nonce.parse::<u64>().ok() != Some(*PROCESS_NONCE) {
        return Err(stale());
    }
    let (id, offset) = position.split_once(':').ok_or_else(stale)?;
    let id = id.parse().map_err(|_| stale())?;
    let offset = offset.parse().map_err(|_| stale())?;
    Ok((id, offset))
}

impl Entry {
    async fn capture(repo: &Repo, d: Diff) -> Result<Self> {
        let mode = d.mode.unwrap_or_default();
        let state = Source::read(repo, mode, d.base.clone()).await?;
        let paths = diff_paths(repo, d.paths, d.since_snapshot).await?;
        let content = generate(
            repo,
            state.target.as_deref(),
            paths,
            d.format.unwrap_or_default(),
        )
        .await?;
        require_current(repo, mode, d.base.clone(), &state).await?;
        Ok(Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            created: Instant::now(),
            directory: repo.0.clone(),
            state,
            mode,
            base: d.base,
            content,
        })
    }

    fn first_page(self, limit: usize) -> Result<Value> {
        let (result, more) = self.page(0, limit)?;
        if more {
            store(self)?;
        }
        Ok(result)
    }

    fn page(&self, offset: usize, limit: usize) -> Result<(Value, bool)> {
        match &self.content {
            Content::Manifest(rows) => manifest_page(self.id, rows, offset, limit),
            Content::Patch(patch) => patch_page(self.id, patch, offset, limit),
        }
    }
}

fn patch_page(id: u64, patch: &str, offset: usize, limit: usize) -> Result<(Value, bool)> {
    let rest = patch.get(offset..).ok_or_else(stale)?;
    let mut size = rest.len().min(limit);
    while !rest.is_char_boundary(size) {
        size -= 1;
    }
    page_result(id, rest, offset, size)
}

fn manifest_page(id: u64, rows: &[Value], offset: usize, limit: usize) -> Result<(Value, bool)> {
    let remaining = rows.get(offset..).ok_or_else(stale)?;
    let mut bytes = 0;
    let count = remaining
        .iter()
        .enumerate()
        .take_while(|(index, row)| {
            let size = row.to_string().len() + usize::from(*index != 0);
            if bytes + size > limit {
                return false;
            }
            bytes += size;
            true
        })
        .count();
    let truncated = count < remaining.len();
    if count == 0 && truncated {
        return Err(ToolError::InvalidParams(
            "max_bytes is too small for a complete manifest row; increase it",
        ));
    }
    let mut result = diff_formats::manifest_result(&remaining[..count], bytes, truncated);
    result["next_cursor"] = json!(next_cursor(id, offset + count, truncated));
    Ok((result, truncated))
}

fn next_cursor(id: u64, position: usize, truncated: bool) -> Option<String> {
    truncated.then(|| format!("{}:{id}:{position}", *PROCESS_NONCE))
}

fn page_result(id: u64, rest: &str, offset: usize, size: usize) -> Result<(Value, bool)> {
    let truncated = size < rest.len();
    if size == 0 && truncated {
        return Err(ToolError::InvalidParams(
            "max_bytes is too small for a UTF-8 character",
        ));
    }
    let next = next_cursor(id, offset + size, truncated);
    Ok((
        json!({"output":&rest[..size],"bytes":size,"truncated":truncated,"next_cursor":next}),
        truncated,
    ))
}

fn cache() -> Result<std::sync::MutexGuard<'static, VecDeque<Arc<Entry>>>> {
    let mut entries = CACHE
        .lock()
        .map_err(|_| ToolError::InternalError("Diff cache lock failed"))?;
    entries.retain(|entry| entry.created.elapsed() < TTL);
    Ok(entries)
}

fn store(entry: Entry) -> Result<()> {
    let mut entries = cache()?;
    if entries.len() == CACHE_LIMIT {
        entries.pop_front();
    }
    entries.push_back(Arc::new(entry));
    Ok(())
}

fn lookup(id: u64, directory: &Path) -> Result<Arc<Entry>> {
    let mut entries = cache()?;
    let index = entries
        .iter()
        .position(|entry| entry.id == id && entry.directory == directory)
        .ok_or_else(stale)?;
    let entry = entries.remove(index).ok_or_else(stale)?;
    entries.push_back(Arc::clone(&entry));
    Ok(entry)
}
