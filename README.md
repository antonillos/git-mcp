# git-mcp

A local, read-only MCP server for trusted Git checkouts on macOS and Linux.
It speaks MCP over stdio and runs a fixed set of Git commands. No OpenCode
service, remote hosting API or credentials are required.

## Build and launch

Use stable Rust with edition 2024 support and a recent Git on PATH.

```sh
./install.sh
"$HOME/.local/libexec/git-mcp/git-mcp" --root /absolute/checkout --root /absolute/worktree
```

The installer builds a locked release, installs the binary under
`~/.local/libexec/git-mcp`, links it in `~/.local/bin` when available,
and installs one shared skill for Codex and OpenCode under
`~/.agents/skills/git-mcp`. Python 3.11+ registers both clients, preserving existing roots.
Use `--no-build` to reuse a release binary or
`--force` to back up and replace a modified skill. See `./install.sh --help`
for directory overrides.

When both OpenCode files exist, the installer updates the file containing
`git-mcp`. New registrations use `opencode.json` when both files exist.
If both declare `git-mcp`, keep a single registration before retrying.

By default the installer trusts this checkout. Repeat `--root /absolute/path`
to select specific directories instead. Restart both clients after installation.
The read-only `repo_root_plan` tool accepts an absolute directory and returns
installer arguments for review. Obtain explicit approval, then run those
arguments from this trusted checkout. The installer resolves symlinks before
persisting roots. An authorized parent includes all nested repositories.

For manual registration use the absolute binary path and arguments. For
example, a Codex configuration fragment is

```toml
[mcp_servers.git-mcp]
command = "/absolute/home/.local/libexec/git-mcp/git-mcp"
args = ["--root", "/absolute/checkout"]
```

## Tools

All three repository tools require the absolute checkout top level as `directory`.
A configured parent grants access to all trusted checkouts beneath it.
A linked worktree may share Git metadata outside that directory.

```json
{"directory":"/absolute/checkout","summary":true,"base":"main"}
```

`repo_inspect` returns the canonical directory, branch (null when detached),
HEAD (null before the first commit), optional resolved base and status counts.
A tracked path can be staged and unstaged but counts once in changed.
Conflicts and individual untracked files count separately. Summary adds
staged and unstaged shortstats. Base resolution does not change those views.

```json
{"directory":"/absolute/checkout","mode":"base","base":"main","paths":["src"],"format":"patch","max_bytes":8192}
```

`repo_diff` defaults to unstaged (index to working tree) and stat.
Staged compares HEAD to index. Base compares a specific commit to the
working tree, including staged changes. Only base mode accepts and requires
a base. Use a simple ASCII ref or commit ID. Up to 64 literal relative paths
are allowed. Untracked files are excluded from diffs. Renames appear as
deletion and addition. Submodules are ignored throughout.

Output includes text, raw byte count and truncated. The default cap is
16 KiB, configurable from 1 to 65536 bytes before UTF-8 conversion. Invalid
bytes are replaced in diffs. Narrow paths for incomplete output. Metadata
must be UTF-8 and fit 4 MiB. Each Git process has a 15 second timeout.
Multiple commands do not form an atomic snapshot.

Use `git_diff_check` for whitespace errors and leftover conflict markers.
Pass `directory`, optional literal `paths`, and `mode` set to `unstaged`
(default) or `staged`. The same `max_bytes` cap applies to raw Git output,
including source lines that are discarded. The result contains `clean`,
`truncated` and `diagnostics` with Git-formatted `path`, one-based `line`
and `message`. Narrow paths if truncated, even if diagnostics is empty.

The `detached` flag is true only for detached HEAD. A new branch without
commits has a null HEAD and `detached: false`. In `repo_diff`, base mode
requires a non-empty reference. Other modes accept omission or null.
Invalid combinations return an MCP tool error with an `invalid_params`
message and a correction. Client cancellation can end a request before a
tool result arrives.

All tool results expose JSON in `structuredContent`. Tool failures set
`isError: true` and provide `error.code` and `error.message`. Invalid RPC
requests may instead produce a JSON-RPC error before tool dispatch.

## Trust boundary

Register only trusted repositories, including their Git configuration,
metadata, attributes and filters. Root checks restrict checkout selection.
They do not sandbox Git. Local clean filters can execute programs and
patches may contain secrets. Review output before sharing. The server
disables optional locks, external diffs, textconv, fsmonitor, hooks, lazy
fetches and global/system configuration. Results can differ from an
interactive shell. There is no generic command, write or history tool.

## Quality

See [project policy](AGENTS.md), [CI](.github/workflows/verify.yml) and
[agent instructions](skills/git-mcp/SKILL.md). The integration suite creates
temporary Git repositories and exercises the server over stdio.
