"""Offline fixtures for the native release notice generator."""

from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory
import unittest

import release_notices


ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts" / "release_notices.py"


class ReleaseNoticeTests(unittest.TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.workspace = self.root / "workspace"
        self.workspace.mkdir()
        self.write(
            "workspace/rust-toolchain.toml",
            (ROOT / "rust-toolchain.toml").read_text(encoding="utf-8"),
        )
        self.write(
            "workspace/Cargo.toml",
            '[workspace]\nresolver = "3"\n'
            'members = ["telegram-connector", "telegram-api", "telegram-mcp-http"]\n',
        )
        packages = [
            ("telegram-connector", "telegram-mcp",
             '[dependencies]\nnormal-dep = { path = "../../normal-dep" }\n'
             '[dev-dependencies]\ndev-dep = { path = "../../dev-dep" }\n'
             '[build-dependencies]\nbuild-dep = { path = "../../build-dep" }\n'
             """[target.'cfg(target_os = "none")'.dependencies]
other-target-dep = { path = "../../other-target-dep" }
"""),
            ("telegram-api", "telegram-api",
             '[features]\nservice = ["dep:service-dep"]\n'
             '[dependencies]\nservice-dep = { path = "../../service-dep", optional = true }\n'),
            ("telegram-mcp-http", "telegram-mcp-http",
             '[dependencies]\nnormal-dep = { path = "../../normal-dep" }\n'
             'gateway-dep = { path = "../../gateway-dep" }\n'),
        ]
        for package, binary, extra in packages:
            self.write(
                f"workspace/{package}/Cargo.toml",
                f'[package]\nname = "{package}"\nversion = "1.0.0"\nedition = "2024"\n'
                f'[[bin]]\nname = "{binary}"\npath = "main.rs"\n' + extra,
            )
            self.write(f"workspace/{package}/main.rs", "fn main() {}\n")
        self.write("workspace/telegram-connector/build.rs", "fn main() {}\n")
        dependencies = (
            "normal-dep", "build-dep", "dev-dep", "service-dep", "gateway-dep", "other-target-dep",
        )
        for name in dependencies:
            self.write(
                f"{name}/Cargo.toml",
                f'[package]\nname = "{name}"\nversion = "1.0.0"\n'
                'edition = "2024"\nlicense-file = "legal/terms"\n',
            )
            self.write(f"{name}/src/lib.rs", "")
            self.write(f"{name}/legal/terms", f"License text for {name}.\n")
        subprocess.run(
            ["cargo", "generate-lockfile", "--offline"],
            cwd=self.workspace, check=True, capture_output=True, timeout=30,
        )

    def write(self, relative_path, text):
        path = self.root / relative_path
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")

    def run_generator(self):
        return subprocess.run(
            [sys.executable, SCRIPT], cwd=self.workspace, capture_output=True,
            text=True, encoding="utf-8", timeout=30,
        )

    def test_combines_native_release_build_graphs(self):
        self.write("normal-dep/vendor/LICENSE", "Vendored license © Example.\n")
        self.write("normal-dep/NOTICE.txt", "Additional notice.\n")

        result = self.run_generator()

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.count("License text for normal-dep."), 1)
        self.assertIn("License text for service-dep.", result.stdout)
        self.assertIn("License text for gateway-dep.", result.stdout)
        self.assertIn("License text for build-dep.", result.stdout)
        self.assertIn("Vendored license © Example.", result.stdout)
        self.assertIn("Additional notice.", result.stdout)
        self.assertNotIn("License text for dev-dep.", result.stdout)
        self.assertNotIn("License text for other-target-dep.", result.stdout)

    def test_missing_primary_license_fails_before_emitting_notices(self):
        self.write(
            "normal-dep/Cargo.toml",
            '[package]\nname = "normal-dep"\nversion = "1.0.0"\n'
            'edition = "2024"\nlicense = "MIT"\n',
        )
        self.write("normal-dep/vendor/LICENSE", "Vendored license.\n")

        result = self.run_generator()

        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(result.stdout, "")
        self.assertIn("normal-dep 1.0.0", result.stderr)
        self.assertIn("license", result.stderr)

    def test_qrcodegen_header_notice_is_scoped_to_reviewed_crate(self):
        package = {
            "name": "qrcodegen", "version": "1.8.0", "source": release_notices.CRATES_IO,
            "manifest_path": str(self.root / "qr" / "Cargo.toml"),
            "license": "MIT", "license_file": None, "repository": None,
        }
        self.write("qr/Cargo.toml", "")
        notice = release_notices.package_notices(package)
        self.assertIn("src/lib.rs", notice)
        self.assertIn("Copyright (c) Project Nayuki", notice)
        self.assertIn("Permission is hereby granted", notice)
        self.assertIn("other dealings in the Software.", " ".join(notice.split()))
        for change in ({"version": "1.8.1"}, {"source": None}):
            with self.assertRaisesRegex(ValueError, "no primary license"):
                release_notices.package_notices(package | change)


if __name__ == "__main__":
    unittest.main()
