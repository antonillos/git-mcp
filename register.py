"""Register the installed binary in user-owned Codex and OpenCode files."""
import json
import os
from pathlib import Path
import re
import sys
import tempfile
import tomllib

NAME = "git-mcp"


def arguments(command, args, binary, roots, write):
    unexpected = "Unexpected git-mcp command. Review the existing registration."
    if Path(command).name != NAME:
        raise ValueError(unexpected)
    enabled = []
    previous = []
    tokens = iter(args)
    for flag in tokens:
        if flag == "--root":
            root = next(tokens, None)
            if not root or root.startswith("-"):
                raise ValueError(unexpected)
            previous.append(root)
        elif flag == "--allow-write" or flag.startswith("--allow-write="):
            enabled.append(flag)
        else:
            raise ValueError(unexpected)
    for flags in (enabled, write):
        if "--allow-write" in flags and any(flag.startswith("--allow-write=") for flag in flags):
            raise ValueError(unexpected)
    merged = dict.fromkeys(previous + roots)
    if "--allow-write" in write and set(previous) - set(roots):
        raise ValueError("List every existing root explicitly to enable writes")
    if "--allow-write" in enabled and not write and set(roots) - set(previous):
        raise ValueError("Cannot add roots to a writable registration without explicit --allow-write")
    flags = write or enabled
    normalized = []
    for flag in flags:
        if "=" not in flag:
            normalized.append(flag)
            continue
        directory = Path(flag.split("=", 1)[1])
        scope = directory.resolve(strict=True)
        if not directory.is_absolute() or not scope.is_dir():
            raise ValueError("Expected an absolute write directory")
        if not any(scope.is_relative_to(Path(root).resolve()) for root in merged):
            raise ValueError("Write directory must be at or below a configured root")
        normalized.append(f"--allow-write={scope}")
    return [binary] + list(dict.fromkeys(normalized)) + [item for path in merged for item in ("--root", path)]


def codex(text, binary, roots, write):
    expected = tomllib.loads(text)
    entry = expected.setdefault("mcp_servers", {}).setdefault(NAME, {})
    command = arguments(entry.get("command", binary), entry.get("args", []), binary, roots, write)
    if not entry:
        text += '\n[mcp_servers.git-mcp]\ncommand = ' + json.dumps(binary) + '\nargs = ' + json.dumps(command[1:]) + '\n'
    else:
        section = re.search(r'(?ms)^\[mcp_servers\.git-mcp\][ \t]*\n(.*?)(?=^\[|\Z)', text)
        if not section:
            raise ValueError("Unsupported Codex table layout")
        body = section[1]
        for key, value in (("command", binary), ("args", command[1:])):
            pattern = rf'(?m)^{key}\s*=.*$'
            if not re.search(pattern, body):
                body += "\n" + key + " = " + json.dumps(value) + "\n"
            else:
                body = re.sub(pattern, lambda _: key + " = " + json.dumps(value), body)
        text = text[:section.start(1)] + body + text[section.end(1):]
    entry.update(command=binary, args=command[1:])
    if tomllib.loads(text) != expected:
        raise ValueError("Invalid generated Codex registration")
    return text


def unique(pairs):
    if len(dict(pairs)) != len(pairs):
        raise ValueError("Duplicate JSON key")
    return dict(pairs)


def parse_opencode(text):
    # Mask comments without moving offsets or touching quoted strings.
    strings = r'"(?:\\.|[^"\\])*"'
    clean = re.sub(strings + r'|//[^\n]*|/\*.*?\*/',
                   lambda m: m[0] if m[0].startswith('"') else re.sub(r'[^\n]', ' ', m[0]), text, flags=re.S)
    clean = re.sub(strings + r'|,(?=\s*[}\]])',
                   lambda m: ' ' if m[0] == ',' else m[0], clean)
    return clean, json.loads(clean, object_pairs_hook=unique)


def select_opencode(config):
    files = [config / name for name in ("opencode.json", "opencode.jsonc")]
    existing = [path for path in files if path.exists()]
    if len(existing) < 2:
        return (existing or files)[0]
    owners = []
    for path in existing:
        if path.is_symlink():
            raise ValueError("Refusing symlinked configuration")
        text = path.read_text()
        if not text.strip():
            continue
        try:
            _, data = parse_opencode(text)
        except ValueError as error:
            raise ValueError(f"Invalid OpenCode configuration {path}: {error}") from error
        mcp = data.get("mcp", {})
        if NAME in mcp or NAME in mcp.get("servers", {}):
            owners.append(path)
    if len(owners) > 1:
        raise ValueError("Duplicate git-mcp registrations. Keep the entry in one OpenCode file.")
    return (owners or files)[0]


def opencode(text, binary, roots, write):
    clean, data = parse_opencode(text if text.strip() else "{}")
    if not text.strip():
        text = "{}"
    mcp = data.get("mcp", {})
    keys = ["mcp", "servers", NAME]
    if "servers" not in mcp and (NAME in mcp or any(isinstance(v, dict) and "type" in v for v in mcp.values())):
        keys.remove("servers")
    obj = data
    start = clean.index("{")
    decoder = json.JSONDecoder()
    for index, key in enumerate(keys + ["command"]):
        if key not in obj:
            if key == "command":
                raise ValueError("Missing OpenCode command")
            value = {"type": "local", "command": arguments(binary, [], binary, roots, write)}
            for parent in reversed(keys[index + 1:]):
                value = {parent: value}
            addition = json.dumps(key) + ": " + json.dumps(value) + ("," if obj else "")
            return text[:start + 1] + addition + text[start + 1:]
        pos = start + 1
        for field in obj:
            pos = clean.index('"', pos)
            _, pos = decoder.raw_decode(clean, pos)
            pos = clean.index(":", pos) + 1
            start = pos + len(clean[pos:]) - len(clean[pos:].lstrip())
            _, pos = decoder.raw_decode(clean, start)
            if field == key:
                break
        if key == "command":
            if obj.get("type") != "local" or not isinstance(obj[key], list):
                raise ValueError("Expected local OpenCode registration")
            cmd = arguments(obj[key][0], obj[key][1:], binary, roots, write)
            return text[:start] + json.dumps(cmd) + text[pos:]
        obj = obj[key]
        if not isinstance(obj, dict):
            raise ValueError("Expected a JSON object")


def register(binary, *paths):
    write = []
    while paths and paths[0].split("=")[0] == "--allow-write":
        write.append(paths[0])
        paths = paths[1:]
    roots = []
    for path in paths:
        root = Path(path).resolve(strict=True)
        if not root.is_dir():
            raise ValueError("Expected a directory")
        roots.append(str(root))
    config = Path(os.environ.get("XDG_CONFIG_HOME", Path.home() / ".config")) / "opencode"
    selected = select_opencode(config)
    plans = []
    for path, merge, default in (
        (Path(os.environ.get("CODEX_HOME", Path.home() / ".codex")) / "config.toml", codex, ""),
        (selected, opencode, "{}"),
    ):
        if path.is_symlink():
            raise ValueError("Refusing symlinked configuration")
        old = path.read_text() if path.exists() else default
        try:
            new = merge(old, binary, roots, write)
        except ValueError as error:
            raise ValueError(f"Cannot process configuration {path}: {error}") from error
        if merge(new, binary, roots, write) != new:
            raise ValueError("Unstable registration")
        if new != old:
            plans.append((path, old, new, default))
    for path, old, new, default in plans:
        path.parent.mkdir(parents=True, exist_ok=True)
        with tempfile.NamedTemporaryFile("w", dir=path.parent, delete=False) as pending:
            pending.write(new)
        try:
            if path.is_symlink() or (path.read_text() if path.exists() else default) != old:
                raise ValueError("Configuration changed during registration")
            os.replace(pending.name, path)
        finally:
            Path(pending.name).unlink(missing_ok=True)


if __name__ == "__main__":
    try:
        register(*sys.argv[1:])
    except (ValueError, OSError) as error:
        sys.exit(f"Registration failed: {error}")
