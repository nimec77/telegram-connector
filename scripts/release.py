"""Prepare native GitHub release archives using Python 3.11+ from the workspace root."""

import argparse
import hashlib
from pathlib import Path
import platform
import re
import subprocess
import sys
import tarfile
import tempfile
import tomllib


PROGRAMS = ("telegram-mcp", "telegram-api", "telegram-mcp-http")
PLATFORMS = ("linux-x86_64", "linux-arm64", "macos-x86_64", "macos-arm64")


def version_tag(requested: str | None) -> str:
    versions = {}
    for name in ("telegram-connector", "telegram-core", "telegram-api", "telegram-mcp-http"):
        with (Path("crates") / name / "Cargo.toml").open("rb") as manifest:
            versions[name] = tomllib.load(manifest)["package"]["version"]
    tag = "v" + versions["telegram-connector"]
    if not re.fullmatch(r"v[0-9]+\.[0-9]+\.[0-9]+", tag):
        raise ValueError(f"expected a stable version tag, got {tag!r}")
    if requested is not None and requested != tag:
        raise ValueError(f"expected tag {tag}, got {requested!r}")
    for name, version in versions.items():
        if "v" + version != tag:
            raise ValueError(f"{name} version {version} disagrees with {tag}")
    return tag


def smoke_test(archive: Path, folder: str, name: str, tag: str) -> None:
    with tempfile.TemporaryDirectory() as temp:
        with tarfile.open(archive) as files:
            files.extractall(temp, filter="data")
        binary = Path(temp) / folder / name
        help_text = subprocess.check_output([binary, "--help"], text=True, timeout=15)
        if f"Usage: {name} " not in help_text:
            raise ValueError(f"unexpected help from {name}")
        if name == "telegram-mcp":
            version = subprocess.check_output([binary, "--version"], text=True, timeout=15)
            if version.strip() != f"{name} {tag[1:]}":
                raise ValueError(f"{name} version disagrees with {tag}")


def package(tag: str, label: str, notices: Path, out: Path) -> None:
    system = {"darwin": "macos", "linux": "linux"}.get(sys.platform)
    arch = {"aarch64": "arm64", "arm64": "arm64", "x86_64": "x86_64"}.get(platform.machine())
    if label != f"{system}-{arch}":
        raise ValueError(f"platform {label} does not match this host ({system}-{arch})")

    out.mkdir(parents=True, exist_ok=False)
    for name in PROGRAMS:
        folder = f"{name}-{tag}-{label}"
        archive = out / f"{folder}.tar.gz"
        sources = {name: Path("target/release") / name, "THIRD-PARTY-NOTICES.txt": notices}
        if name == "telegram-mcp":
            sources["README.md"] = Path("README.md")
            sources["config.example.toml"] = Path("config.example.toml")
        else:
            sources["hosted-services.md"] = Path("docs/hosted-services.md")

        with tarfile.open(archive, "x:gz") as files:
            for dest, source in sources.items():
                if source.is_symlink() or not source.is_file() or not source.stat().st_size:
                    raise ValueError(f"expected a nonempty regular file at {source}")
                member = tarfile.TarInfo(f"{folder}/{dest}")
                member.mode = 0o755 if dest == name else 0o644
                member.size = source.stat().st_size
                with source.open("rb") as stream:
                    files.addfile(member, stream)
        smoke_test(archive, folder, name, tag)


def release_notes(tag: str) -> str:
    changelog = Path("CHANGELOG.md").read_text(encoding="utf-8")
    section = re.search(
        rf"^## \[{re.escape(tag[1:])}\] - [^\n]+\n(.*?)(?=^## |\Z)",
        changelog, re.MULTILINE | re.DOTALL,
    )
    if not section:
        raise ValueError(f"missing changelog section for {tag}")
    root = f"https://github.com/nimec77/telegram-connector/blob/{tag}"
    guidance = (
        f"Download **telegram-mcp** for a [local MCP client]({root}/README.md#installation). "
        f"For a [hosted deployment]({root}/docs/hosted-services.md), download "
        "**telegram-api** and **telegram-mcp-http**.\n\n"
        "Choose `macos` or `linux` and `arm64` or `x86_64`. Verify the selected "
        "archive against `SHA256SUMS` before extracting it. The macOS builds "
        "are not notarized.\n"
    )
    changes = section[1].strip()
    return guidance + (f"\n{changes}\n" if changes else "")


def collect(tag: str, directory: Path) -> None:
    expected = {f"{name}-{tag}-{label}.tar.gz" for name in PROGRAMS for label in PLATFORMS}
    actual = {path.name for path in directory.iterdir()}
    if actual != expected:
        raise ValueError(f"missing {sorted(expected - actual)}, unexpected {sorted(actual - expected)}")
    sums = []
    for name in sorted(expected):
        archive = directory / name
        if archive.is_symlink() or not archive.is_file() or not archive.stat().st_size:
            raise ValueError(f"invalid release archive {name}")
        with archive.open("rb") as stream:
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
        sums.append(f"{digest}  {name}\n")
    (directory / "notes.md").write_text(release_notes(tag), encoding="utf-8")
    (directory / "SHA256SUMS").write_text("".join(sums), encoding="ascii")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("version").add_argument("tag", nargs="?")
    build = commands.add_parser("package")
    build.add_argument("tag")
    build.add_argument("platform", choices=PLATFORMS)
    build.add_argument("notices", type=Path)
    build.add_argument("out", type=Path)
    gather = commands.add_parser("collect")
    gather.add_argument("tag")
    gather.add_argument("directory", type=Path)

    args = parser.parse_args()
    tag = version_tag(args.tag)
    if args.command == "version":
        print(tag)
    elif args.command == "package":
        package(tag, args.platform, args.notices, args.out)
    elif args.command == "collect":
        collect(tag, args.directory)


if __name__ == "__main__":
    try:
        main()
    except (ValueError, OSError, subprocess.SubprocessError, tarfile.TarError) as error:
        sys.exit(f"Release preparation failed: {error}")
