"""Prepare native GitHub release archives using Python 3.11+ from the workspace root."""

import argparse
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


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("version").add_argument("tag", nargs="?")
    build = commands.add_parser("package")
    build.add_argument("tag")
    build.add_argument("platform", choices=PLATFORMS)
    build.add_argument("notices", type=Path)
    build.add_argument("out", type=Path)

    args = parser.parse_args()
    tag = version_tag(args.tag)
    if args.command == "version":
        print(tag)
    elif args.command == "package":
        package(tag, args.platform, args.notices, args.out)


if __name__ == "__main__":
    try:
        main()
    except (ValueError, OSError, subprocess.SubprocessError, tarfile.TarError) as error:
        sys.exit(f"Release preparation failed: {error}")
