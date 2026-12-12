"""Exercise the release helper on disposable workspace fixtures."""

import hashlib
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
            usage = "Usage: ${0##*/} [OPTIONS]" if name == "telegram-mcp" else (
                f"Usage: {name} <config.json>"
            )
            binary.write_text(
                '#!/bin/sh\n'
                'if [ "$1" = "--version" ]; then echo "telegram-mcp 1.2.3"; exit 0; fi\n'
                f'[ "$1" = "--help" ] && echo "{usage}"\n'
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

    def test_stale_compatible_internal_requirement_cannot_ship(self):
        manifest = self.root / "crates/telegram-api/Cargo.toml"
        with manifest.open("a") as stream:
            stream.write('[dependencies]\ntelegram-core = { path = "../telegram-core", version = "1.2.2" }\n')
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

    def test_renamed_stdio_program_echoing_argv_zero_is_not_a_hosted_service(self):
        (self.bins / "telegram-api").write_bytes((self.bins / "telegram-mcp").read_bytes())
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

    def prepare_assets(self, notes=""):
        (self.root / "CHANGELOG.md").write_text(
            "## [Unreleased]\n\nFuture work\n\n"
            f"## [1.2.3] - 2026-12-12\n\n{notes}\n\n"
            "## [1.2.2] - 2026-12-11\n\nOld work\n"
        )
        assets = self.root / "assets"
        assets.mkdir()
        for label in ("linux-x86_64", "macos-arm64"):
            host = assets / f"native-{label}"
            host.mkdir()
            for name in PROGRAMS:
                (host / f"{name}-v1.2.3-{label}.tar.gz").write_bytes(name.encode())
        return assets

    def test_cross_platform_duplicate_is_rejected_before_flattening(self):
        assets = self.prepare_assets()
        extra = assets / "native-macos-arm64/telegram-mcp-v1.2.3-linux-x86_64.tar.gz"
        extra.write_bytes(b"wrong platform")
        self.assertIn(f"unexpected ['{extra.name}']", self.helper(
            "collect", "v1.2.3", "assets", success=False,
        ))
        self.assertFalse((assets / "bundle/SHA256SUMS").exists())

    def test_checksums_cover_every_archive_and_notes_cover_only_this_version(self):
        assets = self.prepare_assets("### Added\n\n- A feature")
        self.helper("collect", "v1.2.3", "assets")
        assets = assets / "bundle"
        lines = (assets / "SHA256SUMS").read_text().splitlines()
        self.assertEqual(len(lines), 6)
        self.assertEqual(lines, sorted(lines, key=lambda line: line.split()[1]))
        for line in lines:
            digest, filename = line.split("  ")
            self.assertEqual(digest, hashlib.sha256((assets / filename).read_bytes()).hexdigest())
        notes = (assets / "notes.md").read_text()
        self.assertIn("- A feature", notes)
        self.assertNotIn("Future work", notes)
        self.assertNotIn("Old work", notes)

    def test_empty_changelog_section_still_has_installation_guidance(self):
        assets = self.prepare_assets()
        self.helper("collect", "v1.2.3", "assets")
        notes = (assets / "bundle/notes.md").read_text()
        self.assertIn("SHA256SUMS", notes)
        self.assertIn("v1.2.3", notes)
        self.assertNotIn("Old work", notes)

    def test_download_verification_hashes_the_actual_release_archives(self):
        bundle = self.prepare_assets() / "bundle"
        self.helper("collect", "v1.2.3", "assets")
        (bundle / "notes.md").unlink()  # GitHub uses it as the release body.
        self.helper("verify", "v1.2.3", bundle)
        (bundle / "telegram-mcp-v1.2.3-linux-x86_64.tar.gz").write_bytes(b"truncated")
        self.assertIn("SHA256SUMS", self.helper("verify", "v1.2.3", bundle, success=False))

    def test_download_verification_rejects_partial_and_extra_assets(self):
        bundle = self.prepare_assets() / "bundle"
        self.helper("collect", "v1.2.3", "assets")
        self.assertIn("notes.md", self.helper("verify", "v1.2.3", bundle, success=False))
        (bundle / "notes.md").unlink()
        missing = "telegram-api-v1.2.3-macos-arm64.tar.gz"
        (bundle / missing).unlink()
        sums = bundle / "SHA256SUMS"
        sums.write_text("".join(line for line in sums.read_text().splitlines(True) if missing not in line))
        self.assertIn(missing, self.helper("verify", "v1.2.3", bundle, success=False))

    def test_past_downloads_verify_independently_of_the_current_checkout(self):
        bundle = self.prepare_assets() / "bundle"
        self.helper("collect", "v1.2.3", "assets")
        (bundle / "notes.md").unlink()
        (self.root / "crates").rename(self.root / "past-workspace")
        self.helper("verify", "v1.2.3", bundle)
        self.assertIn("stable", self.helper("verify", "v1.2.3-rc.1", bundle, success=False))

    def test_first_release_still_requires_all_four_platforms(self):
        downloads = self.root / "downloads"
        downloads.mkdir()
        for label in ("macos-arm64", "linux-x86_64", "macos-x86_64", "linux-arm64"):
            for name in PROGRAMS:
                (downloads / f"{name}-v0.33.6-{label}.tar.gz").write_bytes(b"archive")
        digest = hashlib.sha256(b"archive").hexdigest()
        (downloads / "SHA256SUMS").write_text("".join(
            f"{digest}  {file.name}\n" for file in sorted(downloads.glob("*.tar.gz"))
        ))
        self.helper("verify", "v0.33.6", downloads)
        (downloads / "telegram-mcp-v0.33.6-linux-arm64.tar.gz").unlink()
        self.assertIn("linux-arm64", self.helper("verify", "v0.33.6", downloads, success=False))

    def test_future_releases_reject_retired_platforms(self):
        assets = self.prepare_assets()
        for label in ("linux-arm64", "macos-x86_64"):
            extra = assets / f"native-{label}"
            extra.mkdir()
            self.assertIn("unexpected ['native-", self.helper(
                "collect", "v1.2.3", assets, success=False,
            ))
            extra.rmdir()

    def test_missing_extra_or_empty_asset_cannot_produce_a_manifest(self):
        assets = self.prepare_assets()
        for extra in ("config.toml", "telegram-mcp-v1.2.2-linux-arm64.tar.gz"):
            (assets / extra).write_bytes(b"extra")
            self.assertIn(extra, self.helper("collect", "v1.2.3", "assets", success=False))
            (assets / extra).unlink()
        bad = assets / "native-macos-arm64/telegram-api-v1.2.3-macos-arm64.tar.gz"
        bad.unlink()
        self.assertIn(bad.name, self.helper("collect", "v1.2.3", "assets", success=False))
        bad.write_bytes(b"")
        self.assertIn(bad.name, self.helper("collect", "v1.2.3", "assets", success=False))
        self.assertFalse((assets / "bundle/SHA256SUMS").exists())
