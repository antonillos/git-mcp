#!/usr/bin/env python3
"""Compare real MCP review sessions on disposable copies of a Git fixture."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time

CANDIDATE = Path(__file__).resolve().parents[1] / "target/release/git-mcp"
PAGE = 16384


def encode(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"))


class Client:
    def __init__(self, binary, repo, payload_dir):
        self.process = subprocess.Popen(
            [str(binary), "--root", str(repo)], stdin=subprocess.PIPE,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        self.sequence = 0
        self.calls = []
        self.payload_dir = payload_dir
        self.rpc("initialize", {"protocolVersion": "2025-03-26", "capabilities": {},
                                "clientInfo": {"name": "git-review-benchmark", "version": "1"}})
        self.send({"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}})

    def send(self, message):
        data = (encode(message) + "\n").encode()
        self.process.stdin.write(data)
        self.process.stdin.flush()
        return len(data)

    def rpc(self, method, params):
        self.sequence += 1
        start = time.perf_counter()
        sent = self.send({"jsonrpc": "2.0", "id": self.sequence, "method": method, "params": params})
        raw = self.process.stdout.readline()
        elapsed = (time.perf_counter() - start) * 1000
        if not raw:
            raise RuntimeError("MCP server exited: " + self.process.stderr.read().decode())
        response = json.loads(raw)
        if "error" in response:
            raise RuntimeError(response["error"])
        return response["result"], sent, len(raw), elapsed

    def tool(self, name, arguments):
        result, sent, received, elapsed = self.rpc("tools/call", {"name": name, "arguments": arguments})
        if result.get("isError"):
            raise RuntimeError(result)
        content = result.get("content", [])
        texts = [item["text"] for item in content if item.get("type") == "text"]
        obj = result.get("structuredContent")
        if obj is None:
            obj = json.loads(texts[0])
        # Structured content often duplicates the text. Count the text once.
        payload = "\n".join(texts) if texts else encode(obj)
        path = self.payload_dir / f"{len(self.calls):04}.txt"
        path.write_text(payload, encoding="utf-8")
        self.calls.append({"tool": name, "ms": round(elapsed, 3), "sent_bytes": sent,
                           "received_bytes": received, "text_bytes": len(payload.encode()),
                           "payload": path})
        return obj

    def close(self):
        self.process.stdin.close()
        self.process.wait(timeout=15)


def patch(client, repo, cursor=False, page_size=PAGE):
    args = {"directory": str(repo), "format": "patch", "max_bytes": page_size}
    if cursor:
        args["paginate"] = True
    chunks = []
    offset = 0
    while True:
        page = client.tool("repo_diff", args)
        chunk = page["output"]
        chunks.append(chunk)
        offset += len(chunk.encode())
        if not page["truncated"]:
            break
        if not chunk:
            raise RuntimeError("Empty truncated patch page")
        if cursor:
            token = page["next_cursor"]
            if not token:
                raise RuntimeError("Missing diff cursor")
            args = {"directory": str(repo), "cursor": token, "max_bytes": page_size}
        else:
            if page["next_offset"] != offset:
                raise RuntimeError("Unexpected patch offset")
            args["offset_bytes"] = offset
    return "".join(chunks)


def digest(text):
    return hashlib.sha256(text.encode()).hexdigest()


def review(client, repo, arm):
    if arm == "baseline":
        first = patch(client, repo)
        second = patch(client, repo)
        if first != second:
            raise RuntimeError("Baseline revalidation failed")
    else:
        snapshot = client.tool("repo_snapshot", {"directory": str(repo), "token_only": True})["snapshot"]
        first = patch(client, repo)
        valid = client.tool("repo_validate_snapshot", {"directory": str(repo), "snapshot": snapshot})
        if valid.get("valid") is not True:
            raise RuntimeError("Snapshot validation failed")
    if not first or "diff --git " not in first or "@@ " not in first:
        raise RuntimeError("Patch is not a reviewable source diff")
    return first


def count_tokens(calls, tokenizer):
    for call in calls:
        path = call.pop("payload")
        completed = subprocess.run([str(tokenizer), str(path)], check=True,
                                   stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        call["tokens_o200k"] = json.loads(completed.stdout)["tokens"]


def run(args):
    with tempfile.TemporaryDirectory(prefix="git-review-", dir=args.temp_parent) as temp:
        temp = Path(temp)
        results = []
        for fixture in args.fixture:
            patches = {}
            sessions = []
            for arm in args.order.split(","):
                repo = temp / f"{fixture}-{arm}"
                shutil.copytree(args.fixtures / fixture, repo, symlinks=True)
                payload_dir = temp / f"payload-{fixture}-{arm}"
                payload_dir.mkdir()
                binary = args.baseline if arm == "baseline" else args.candidate
                client = Client(binary, repo, payload_dir)
                try:
                    patches[arm] = review(client, repo, arm)
                    calls = client.calls[:]
                    # The pagination and compact formats are checked separately from timed review.
                    extra = {}
                    if arm == "candidate":
                        paged = patch(client, repo, cursor=True)
                        if paged != patches[arm]:
                            raise RuntimeError("Cursor patch differs from legacy patch")
                        for fmt in ("manifest", "hunks"):
                            obj = client.tool("repo_diff", {"directory": str(repo), "format": fmt,
                                                           "max_bytes": 65536})
                            if obj.get("truncated"):
                                raise RuntimeError(f"Truncated {fmt}")
                            extra[fmt] = obj
                        paths = [entry[0] for entry in extra["manifest"]["entries"]]
                        if not paths or any(path not in paged for path in paths):
                            raise RuntimeError("Manifest paths missing from patch")
                        if "@@ " not in extra["hunks"]["output"] or "benchmark change" not in paged:
                            raise RuntimeError("Hunks are not reviewable")
                    extra_calls = client.calls[len(calls):]
                finally:
                    client.close()
                count_tokens(calls, args.tokenizer)
                count_tokens(extra_calls, args.tokenizer)
                format_summary = {}
                if arm == "candidate":
                    format_summary = {
                        "manifest_entries": len(extra["manifest"]["entries"]),
                        "manifest_bytes": extra["manifest"]["bytes"],
                        "hunks_bytes": extra["hunks"]["bytes"],
                        "cursor_matches_legacy": True,
                        "reviewable_changes": True,
                    }
                sessions.append({"arm": arm, "calls": calls, "format_checks": extra_calls,
                                 "format_summary": format_summary, "call_count": len(calls),
                                 "tokens_o200k": sum(c["tokens_o200k"] for c in calls),
                                 "total_ms": round(sum(c["ms"] for c in calls), 3),
                                 "sent_bytes": sum(c["sent_bytes"] for c in calls),
                                 "received_bytes": sum(c["received_bytes"] for c in calls),
                                 "text_bytes": sum(c["text_bytes"] for c in calls)})
            if patches["baseline"] != patches["candidate"]:
                raise RuntimeError("Baseline and candidate patches differ")
            results.append({"fixture": fixture, "patch_sha256": digest(patches["baseline"]),
                            "patch_bytes": len(patches["baseline"].encode()), "sessions": sessions})
        return {"trial": args.trial, "order": args.order, "results": results}


def isolated_git(repo, *arguments):
    env = {key: value for key, value in os.environ.items() if not key.startswith("GIT_")}
    env.update({"GIT_DIR": str(repo / ".git"), "GIT_WORK_TREE": str(repo),
                "GIT_INDEX_FILE": str(repo / ".git" / "index")})
    return subprocess.run(["git", "-c", "core.hooksPath=/dev/null", *arguments],
                          cwd=repo, env=env, check=True, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE).stdout


def check_fixture(repo):
    if repo.is_symlink() or not repo.is_dir() or (repo / ".git").is_symlink() or not (repo / ".git").is_dir():
        raise RuntimeError("Performance fixture must be a local checkout with a .git directory")
    for root, dirs, files in os.walk(repo, followlinks=False):
        if any((Path(root) / name).is_symlink() for name in dirs + files):
            raise RuntimeError("Performance fixture must not contain symlinks")


def performance_case(client, repo, fixture, arm, case):
    extension = "rs" if fixture == "rust" else "java"
    name = f"source {0 if case == 'staged' else 1:02}.{extension}"
    scope = {}
    if arm == "candidate" and case == "staged":
        scope["scope"] = "staged"
    elif arm == "candidate" and case == "path":
        scope["paths"] = [name]
    arguments = {"directory": str(repo), **scope}
    start = len(client.calls)
    snapshot = client.tool("repo_snapshot", {**arguments, "token_only": True})["snapshot"]
    valid = client.tool("repo_validate_snapshot", {**arguments, "snapshot": snapshot})
    if valid.get("valid") is not True:
        raise RuntimeError(f"{case} snapshot was not initially valid")
    measured = client.calls[start:]
    path = repo / name
    original = path.read_bytes()
    stat = path.stat()
    if not original:
        raise RuntimeError("Cannot mutate empty fixture file")
    changed = bytes([original[0] ^ 1]) + original[1:]
    original_oid = isolated_git(repo, "rev-parse", f":{name}") if case == "staged" else None
    try:
        path.write_bytes(changed)
        if case == "staged":
            isolated_git(repo, "add", "--", name)
            if isolated_git(repo, "rev-parse", f":{name}") == original_oid:
                raise RuntimeError("Staged mutation did not change the index")
        os.utime(path, ns=(stat.st_atime_ns, stat.st_mtime_ns))
        invalid = client.tool("repo_validate_snapshot", {**arguments, "snapshot": snapshot})
        if invalid.get("valid") is not False:
            raise RuntimeError(f"{case} snapshot missed an equal-size mutation")
    finally:
        path.write_bytes(original)
        if case == "staged":
            isolated_git(repo, "add", "--", name)
            if isolated_git(repo, "rev-parse", f":{name}") != original_oid:
                raise RuntimeError("Failed to restore staged fixture")
        os.utime(path, ns=(stat.st_atime_ns, stat.st_mtime_ns))
    return measured


def run_performance(args):
    with tempfile.TemporaryDirectory(prefix="git-performance-", dir=args.temp_parent) as temp:
        temp = Path(temp)
        results = []
        for fixture in args.fixture:
            sessions = []
            patches = {}
            for arm in args.order.split(","):
                repo = temp / f"{fixture}-{arm}"
                check_fixture(args.fixtures / fixture)
                shutil.copytree(args.fixtures / fixture, repo, symlinks=True)
                check_fixture(repo)
                payload_dir = temp / f"payload-{fixture}-{arm}"
                payload_dir.mkdir()
                binary = args.baseline if arm == "baseline" else args.candidate
                client = Client(binary, repo, payload_dir)
                try:
                    # Warm both servers with the same full snapshot and validation.
                    warm = client.tool("repo_snapshot", {"directory": str(repo), "token_only": True})["snapshot"]
                    if client.tool("repo_validate_snapshot", {"directory": str(repo), "snapshot": warm}).get("valid") is not True:
                        raise RuntimeError("Warm snapshot validation failed")
                    rounds = []
                    for _ in range(2):
                        cases = {}
                        for case in ("full", "staged", "path"):
                            calls = performance_case(client, repo, fixture, arm, case)
                            count_tokens(calls, args.tokenizer)
                            cases[case] = {"calls": calls, "initially_valid": True,
                                           "mutation_detected": True}
                        start = len(client.calls)
                        result = patch(client, repo, cursor=True, page_size=4096)
                        calls = client.calls[start:]
                        count_tokens(calls, args.tokenizer)
                        cases["patch"] = {"calls": calls}
                        if arm in patches and patches[arm] != result:
                            raise RuntimeError("Patch changed between rounds")
                        patches[arm] = result
                        rounds.append(cases)
                finally:
                    client.close()
                sessions.append({"arm": arm, "rounds": rounds})
            if patches["baseline"] != patches["candidate"]:
                raise RuntimeError("Baseline and candidate patches differ")
            if not patches["baseline"] or "diff --git " not in patches["baseline"]:
                raise RuntimeError("Patch is not a reviewable source diff")
            results.append({"fixture": fixture, "patch_sha256": digest(patches["baseline"]),
                            "patch_bytes": len(patches["baseline"].encode()),
                            "sessions": sessions})
        return {"trial": args.trial, "order": args.order, "performance": True, "results": results}


def prepare(root, seeds):
    root.mkdir(parents=True, exist_ok=True)
    if any((root / name).exists() for name in seeds):
        raise RuntimeError("Refusing to overwrite an existing fixture")

    def git(repo, *args):
        subprocess.run(["git", "-c", "core.autocrlf=false", "-c", "commit.gpgsign=false",
                        "-c", "user.name=Benchmark", "-c", "user.email=bench@example.invalid",
                        *args], cwd=repo, check=True, stdout=subprocess.PIPE,
                       stderr=subprocess.PIPE)

    for name, seed in seeds.items():
        repo = root / name
        repo.mkdir()
        git(repo, "init", "-q")
        extension = "rs" if name == "rust" else "java"
        source = seed.read_text(encoding="utf-8")
        for i in range(12):
            (repo / f"source {i:02}.{extension}").write_text(source, encoding="utf-8")
        git(repo, "add", ".")
        git(repo, "commit", "-qm", "Initial fixture")
        for i in range(12):
            path = repo / f"source {i:02}.{extension}"
            lines = source.splitlines(keepends=True)
            for position in range(20, len(lines), 43):
                lines[position] = lines[position].rstrip("\n") + " /* benchmark change */\n"
            path.write_text("".join(lines), encoding="utf-8")
        git(repo, "add", f"source 00.{extension}")
        with (repo / f"source 01.{extension}").open("a", encoding="utf-8") as out:
            out.write("// Additional unstaged change\n")
        (repo / f"untracked.{extension}").write_text("// Untracked fixture\n", encoding="utf-8")


def main():
    parser = argparse.ArgumentParser(description=__doc__,
        epilog="Prepare fixtures with --prepare --rust-seed FILE --java-seed FILE. "
               "Then run with --baseline FILE --tokenizer FILE --trial ID --order baseline,candidate.")
    parser.add_argument("--fixtures", type=Path, required=True, help="Directory containing rust and java checkouts")
    parser.add_argument("--prepare", action="store_true", help="Create disposable fixtures from seeds")
    parser.add_argument("--performance", action="store_true", help="Compare snapshot and paginated patch performance")
    parser.add_argument("--rust-seed", type=Path)
    parser.add_argument("--java-seed", type=Path)
    parser.add_argument("--baseline", type=Path, help="Baseline git-mcp executable")
    parser.add_argument("--tokenizer", type=Path, help="session_payload executable using o200k_base")
    parser.add_argument("--trial")
    parser.add_argument("--order", choices=["baseline,candidate", "candidate,baseline"])
    parser.add_argument("--fixture", choices=["rust", "java"], action="append")
    parser.add_argument("--candidate", type=Path, default=CANDIDATE)
    parser.add_argument("--temp-parent", type=Path, default=None)
    args = parser.parse_args()
    if args.prepare:
        if not args.rust_seed or not args.java_seed:
            parser.error("--prepare requires --rust-seed and --java-seed")
        prepare(args.fixtures, {"rust": args.rust_seed, "java": args.java_seed})
        return
    if not all((args.baseline, args.tokenizer, args.trial, args.order)):
        parser.error("benchmark requires --baseline, --tokenizer, --trial and --order")
    args.baseline = args.baseline.resolve()
    args.candidate = args.candidate.resolve()
    args.tokenizer = args.tokenizer.resolve()
    args.fixtures = args.fixtures.resolve()
    args.fixture = args.fixture or ["rust", "java"]
    if args.temp_parent:
        args.temp_parent.mkdir(parents=True, exist_ok=True)
    print(json.dumps(run_performance(args) if args.performance else run(args), indent=2, ensure_ascii=False))


if __name__ == "__main__":
    main()
