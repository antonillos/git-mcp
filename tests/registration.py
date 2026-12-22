import os
from pathlib import Path
import subprocess
import tempfile
import tomllib
import unittest


class Registration(unittest.TestCase):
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
