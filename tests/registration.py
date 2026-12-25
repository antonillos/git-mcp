import json
import os
from pathlib import Path
import subprocess
import tempfile
import tomllib
import unittest


class Registration(unittest.TestCase):
    def test_fresh_registration_is_read_only(self):
        with tempfile.TemporaryDirectory() as tmp:
            env = dict(os.environ, CODEX_HOME=tmp, XDG_CONFIG_HOME=tmp)
            subprocess.run(["python3", "register.py", "/bin/git-mcp", tmp],
                           env=env, check=True)
            for name in ("config.toml", "opencode/opencode.json"):
                content = (Path(tmp) / name).read_text()
                self.assertIn("--root", content)
                self.assertNotIn("--allow-write", content)

    def test_duplicate_registration_preserves_both_files(self):
        with tempfile.TemporaryDirectory() as tmp:
            env = dict(os.environ, CODEX_HOME=tmp, XDG_CONFIG_HOME=tmp)
            config = Path(tmp) / "opencode"
            config.mkdir()
            files = [config / name for name in ("opencode.json", "opencode.jsonc")]
            content = '{"mcp":{"servers":{"git-mcp":{"type":"local","command":["/bin/git-mcp"]}}}}'
            for path in files:
                path.write_text(content)
            result = subprocess.run(["python3", "register.py", "/bin/git-mcp", tmp],
                                    env=env, capture_output=True, text=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("Duplicate git-mcp", result.stderr)
            self.assertFalse((Path(tmp) / "config.toml").exists())
            for path in files:
                self.assertEqual(path.read_text(), content)

    def test_coexisting_files(self):
        for owner in ("opencode.json", "opencode.jsonc", None):
            with self.subTest(owner=owner), tempfile.TemporaryDirectory() as tmp:
                env = dict(os.environ, CODEX_HOME=tmp, XDG_CONFIG_HOME=tmp)
                config = Path(tmp) / "opencode"
                config.mkdir()
                expected = owner or "opencode.json"
                for name in ("opencode.json", "opencode.jsonc"):
                    content = '{"mcp":{"servers":{"git-mcp":{"type":"local","command":["/bin/git-mcp"]}}}}' if name == owner else '{}'
                    (config / name).write_text(content)
                for _ in range(2):
                    subprocess.run(["python3", "register.py", "/bin/git-mcp", tmp],
                                   env=env, check=True)
                for path in config.iterdir():
                    if path.name == expected:
                        self.assertEqual(path.read_text().count("--root"), 1)
                    else:
                        self.assertEqual(path.read_text(), "{}")

    def test_preserve_delimiters_in_existing_roots(self):
        with tempfile.TemporaryDirectory() as tmp:
            env = dict(os.environ, CODEX_HOME=tmp, XDG_CONFIG_HOME=tmp)
            config = Path(tmp) / "opencode" / "opencode.jsonc"
            config.parent.mkdir()
            config.write_text(
                '{"mcp":{"servers":{"git-mcp":{"type":"local","command":'
                '["/bin/git-mcp","--root","/a,}","--root","/b, ]",],},},},}'
            )
            subprocess.run(["python3", "register.py", "/bin/git-mcp", tmp],
                           env=env, check=True)
            self.assertIn('"/a,}"', config.read_text())
            self.assertIn('"/b, ]"', config.read_text())

    def write_opencode_command(self, root, *args):
        config = root / "opencode" / "opencode.json"
        config.parent.mkdir()
        entry = {"type": "local", "command": ["/bin/git-mcp", *args]}
        config.write_text(json.dumps({"mcp": {"git-mcp": entry}}))
        return config

    def test_interleaved_opencode_arguments_are_normalized(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            other = root / "other"
            other.mkdir()
            env = dict(os.environ, CODEX_HOME=tmp, XDG_CONFIG_HOME=tmp)
            flags = [f"--allow-write={root}", f"--allow-write={other}"]
            config = self.write_opencode_command(root, "--root", str(root), flags[0],
                                                 "--root", str(other), flags[1])
            subprocess.run(["python3", "register.py", "/bin/git-mcp", root],
                           env=env, check=True)
            entry = json.loads(config.read_text())["mcp"]["git-mcp"]
            self.assertEqual(entry["command"], ["/bin/git-mcp", *flags,
                                                "--root", str(root), "--root", str(other)])

    def test_interleaved_opencode_registration_is_idempotent(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            env = dict(os.environ, CODEX_HOME=tmp, XDG_CONFIG_HOME=tmp)
            config = self.write_opencode_command(root, "--root", str(root), "--allow-write")
            command = ["python3", "register.py", "/bin/git-mcp", root]
            subprocess.run(command, env=env, check=True)
            generated = config.read_text()
            subprocess.run(command, env=env, check=True)
            self.assertEqual(config.read_text(), generated)

    def test_interleaved_opencode_rejects_unknown_flag(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            env = dict(os.environ, CODEX_HOME=tmp, XDG_CONFIG_HOME=tmp)
            config = self.write_opencode_command(root, "--root", str(root),
                                                 "--allow-write", "--unknown")
            original = config.read_text()
            result = subprocess.run(["python3", "register.py", "/bin/git-mcp", root],
                                    env=env, capture_output=True, text=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("Unexpected git-mcp command", result.stderr)
            self.assertEqual(config.read_text(), original)

    def test_interleaved_opencode_requires_all_existing_roots_to_enable_writes(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            other = root / "other"
            other.mkdir()
            env = dict(os.environ, CODEX_HOME=tmp, XDG_CONFIG_HOME=tmp)
            config = self.write_opencode_command(root, "--root", str(root),
                                                 f"--allow-write={root}", "--root", str(other))
            original = config.read_text()
            result = subprocess.run(["python3", "register.py", "/bin/git-mcp", "--allow-write", root],
                                    env=env, capture_output=True, text=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("List every existing root explicitly to enable writes", result.stderr)
            self.assertEqual(config.read_text(), original)

    def test_worktree_scope(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            scope = root / "worktrees"
            scope.mkdir()
            env = dict(os.environ, CODEX_HOME=tmp, XDG_CONFIG_HOME=tmp)
            command = ["python3", "register.py", "/bin/git-mcp"]
            for invalid in (root.parent,):
                result = subprocess.run([*command, f"--allow-write={invalid}", root],
                                        env=env, capture_output=True)
                self.assertNotEqual(result.returncode, 0)
            flag = f"--allow-write={root}"
            subprocess.run([*command, flag, root], env=env, check=True)
            subprocess.run([*command, root], env=env, check=True)
            for path in ("config.toml", "opencode/opencode.json"):
                self.assertEqual((root / path).read_text().count(flag), 1)

    def test_multiple_worktree_scopes(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            first = root / "first"
            second = root / "second"
            first.mkdir()
            second.mkdir()
            env = dict(os.environ, CODEX_HOME=tmp, XDG_CONFIG_HOME=tmp)
            command = ["python3", "register.py", "/bin/git-mcp"]
            flags = [f"--allow-write={first}", f"--allow-write={second}"]
            subprocess.run([*command, *flags, root], env=env, check=True)
            subprocess.run([*command, root], env=env, check=True)
            for path in ("config.toml", "opencode/opencode.json"):
                text = (root / path).read_text()
                for flag in flags:
                    self.assertEqual(text.count(flag), 1)

    def test_write_scope(self):
        with tempfile.TemporaryDirectory() as tmp:
            env = dict(os.environ, CODEX_HOME=tmp, XDG_CONFIG_HOME=tmp)
            command = ["python3", "register.py", "/bin/git-mcp"]
            other = Path(tmp) / "other"
            other.mkdir()
            subprocess.run([*command, tmp], env=env, check=True)
            for args in (["--allow-write", other], ["--allow-write", tmp], [tmp], [other]):
                result = subprocess.run([*command, *args], env=env, capture_output=True)
                self.assertEqual(result.returncode == 0, args[-1] == tmp)
            for path in ("config.toml", "opencode/opencode.json"):
                text = (Path(tmp) / path).read_text()
                self.assertEqual(text.count("--allow-write"), 1)
                self.assertNotIn(str(other), text)

    def test_invalid_config_reports_file_and_original_line(self):
        with tempfile.TemporaryDirectory() as tmp:
            env = dict(os.environ, CODEX_HOME=tmp, XDG_CONFIG_HOME=tmp)
            config = Path(tmp) / "opencode" / "opencode.jsonc"
            config.parent.mkdir()
            config.write_text('{\n/* comment\non two lines */\n"a": 1\n"b": 2\n}')
            result = subprocess.run(["python3", "register.py", "/bin/git-mcp", tmp],
                                    env=env, capture_output=True, text=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn(str(config), result.stderr)
            self.assertIn("line 5", result.stderr)
            self.assertFalse((Path(tmp) / "config.toml").exists())

    def test_merge_and_retry(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            env = dict(os.environ, CODEX_HOME=tmp, XDG_CONFIG_HOME=tmp)
            config = root / "opencode" / "opencode.jsonc"
            config.parent.mkdir()
            config.write_text('{"mcp":{"servers":{ /* keep */ "other":{},}},}')
            codex = root / "config.toml"
            codex.write_text('model = "test"\n')
            command = ["python3", "register.py", "/bin/git-mcp"]
            for directory in (root, config.parent, config.parent):
                subprocess.run([*command, directory], env=env, check=True)
            data = tomllib.loads(codex.read_text())
            self.assertEqual(data["model"], "test")
            self.assertEqual(data["mcp_servers"]["git-mcp"]["args"].count("--root"), 2)
            self.assertEqual(config.read_text().count("--root"), 2)
            self.assertIn('/* keep */ "other":{}', config.read_text())


if __name__ == "__main__":
    unittest.main()
