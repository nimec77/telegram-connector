"""Exercise the release helper on disposable workspace fixtures."""

from pathlib import Path
import platform
import subprocess
import sys
import tarfile
import tempfile
import unittest


SCRIPT = Path(__file__).with_name("release.py").resolve()
PROGRAMS = ("telegram-mcp", "telegram-api", "telegram-mcp-http")
HOST = ("macos" if sys.platform == "darwin" else "linux") + "-" + (
    "arm64" if platform.machine() in ("arm64", "aarch64") else "x86_64"
)


class ReleaseTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.bins = self.root / "target/release"
        self.bins.mkdir(parents=True)
        for member in ("telegram-connector", "telegram-core", "telegram-api", "telegram-mcp-http"):
            path = self.root / "crates" / member
            path.mkdir(parents=True)
            (path / "Cargo.toml").write_text(f'[package]\nname = "{member}"\nversion = "1.2.3"\n')
        for name in PROGRAMS:
            binary = self.bins / name
            binary.write_text(
                '#!/bin/sh\n'
                'if [ "$1" = "--version" ]; then echo "telegram-mcp 1.2.3"; exit 0; fi\n'
                f'[ "$1" = "--help" ] && echo "Usage: {name} [OPTIONS]"\n'
            )
            binary.chmod(0o755)
        (self.root / "docs").mkdir()
        for file in ("README.md", "config.example.toml", "docs/hosted-services.md", "notices"):
            (self.root / file).write_text(f"example {file}\n")

    def helper(self, *args, success=True):
        result = subprocess.run(
            [sys.executable, SCRIPT, *args], cwd=self.root,
            capture_output=True, text=True, timeout=20,
        )
        self.assertEqual(result.returncode == 0, success, result.stderr)
        return result.stdout.strip() if success else result.stderr

    def test_tag_must_match_all_four_packages(self):
        self.assertEqual(self.helper("version"), "v1.2.3")
        self.assertEqual(self.helper("version", "v1.2.3"), "v1.2.3")
        for wrong in ("1.2.3", "v1.2.30", "v1.2.3-rc.1", "v1.2.3\nextra"):
            self.assertIn("tag", self.helper("version", wrong, success=False))
        (self.root / "crates/telegram-core/Cargo.toml").write_text(
            '[package]\nname = "telegram-core"\nversion = "1.2.4"\n'
        )
        self.assertIn("telegram-core", self.helper("version", "v1.2.3", success=False))

    def package(self, success=True):
        return self.helper("package", "v1.2.3", HOST, "notices", "assets", success=success)

    def test_archives_contain_only_one_program_and_its_setup_files(self):
        (self.bins / "session.bin").write_text("private")
        (self.root / "config.toml").write_text("private")
        self.package()
        self.assertEqual(len(list((self.root / "assets").iterdir())), 3)
        for name in PROGRAMS:
            folder = f"{name}-v1.2.3-{HOST}"
            docs = ["README.md", "config.example.toml"] if name == "telegram-mcp" else [
                "hosted-services.md"
            ]
            with tarfile.open(self.root / "assets" / f"{folder}.tar.gz") as archive:
                self.assertCountEqual(archive.getnames(), [
                    f"{folder}/{file}" for file in [name, *docs, "THIRD-PARTY-NOTICES.txt"]
                ])
                self.assertEqual(archive.getmember(f"{folder}/{name}").mode, 0o755)
                self.assertEqual(archive.extractfile(f"{folder}/{name}").read(),
                                 (self.bins / name).read_bytes())
                self.assertEqual(archive.extractfile(f"{folder}/THIRD-PARTY-NOTICES.txt").read(),
                                 b"example notices\n")

    def test_broken_program_fails_the_smoke_check(self):
        (self.bins / "telegram-api").write_text("#!/bin/sh\nexit 3\n")
        self.assertIn("telegram-api", self.package(success=False))

    def test_wrong_program_fails_the_smoke_check(self):
        (self.bins / "telegram-api").write_bytes((self.bins / "telegram-mcp-http").read_bytes())
        self.assertIn("telegram-api", self.package(success=False))

    def test_refuses_symlinked_config_example(self):
        example = self.root / "config.example.toml"
        example.unlink()
        example.symlink_to(self.root / "notices")
        self.assertIn("config.example.toml", self.package(success=False))

    def test_rejects_incorrect_platform_label(self):
        wrong = "macos-arm64" if HOST != "macos-arm64" else "linux-x86_64"
        self.assertIn("platform", self.helper(
            "package", "v1.2.3", wrong, "notices", "assets", success=False,
        ))
