"""Prepare native GitHub release archives using Python 3.11+ from the workspace root."""

import argparse
import hashlib
from pathlib import Path
import platform
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import tomllib


PROGRAMS = ("telegram-mcp", "telegram-api", "telegram-mcp-http")
PLATFORMS = ("linux-x86_64", "macos-arm64")


def require_stable_tag(tag: str) -> None:
    if not re.fullmatch(r"v[0-9]+\.[0-9]+\.[0-9]+", tag):
        raise ValueError(f"expected a stable version tag, got {tag!r}")


def version_tag(requested: str | None) -> str:
    members = {}
    for name in ("telegram-connector", "telegram-core", "telegram-api", "telegram-mcp-http"):
        with (Path("crates") / name / "Cargo.toml").open("rb") as manifest:
            members[name] = tomllib.load(manifest)
    version = members["telegram-connector"]["package"]["version"]
    tag = "v" + version
    require_stable_tag(tag)
    if requested is not None and requested != tag:
        raise ValueError(f"expected tag {tag}, got {requested!r}")
    for name, member in members.items():
        if member["package"]["version"] != version:
            raise ValueError(f"{name} version disagrees with {tag}")
        for section in ("dependencies", "dev-dependencies", "build-dependencies"):
            for dep, spec in member.get(section, {}).items():
                if isinstance(spec, dict) and spec.get("package", dep) in members:
                    if "path" in spec and "version" in spec and spec["version"] != version:
                        raise ValueError(f"{name} requirement for {dep} disagrees with {tag}")
    return tag


def smoke_test(archive: Path, folder: str, name: str, tag: str) -> None:
    with tempfile.TemporaryDirectory() as temp:
        with tarfile.open(archive) as files:
            files.extractall(temp, filter="data")
        binary = Path(temp) / folder / name
        help_text = subprocess.check_output([binary, "--help"], text=True, timeout=15)
        # clap takes the executable name from argv[0], even for a renamed connector.
        arguments = "[OPTIONS]" if name == "telegram-mcp" else "<config.json>"
        if f"Usage: {name} {arguments}" not in help_text.splitlines():
            raise ValueError(f"unexpected help from {name}")
        if name == "telegram-mcp":
            version = subprocess.check_output([binary, "--version"], text=True, timeout=15)
            if version.strip() != f"{name} {tag[1:]}":
                raise ValueError(f"{name} version disagrees with {tag}")


def package(tag: str, label: str, notices: Path, out: Path) -> None:
    system = {"darwin": "macos", "linux": "linux"}.get(sys.platform)
    arch = {"aarch64": "arm64", "arm64": "arm64", "x86_64": "x86_64"}.get(platform.machine())
    if not system or not arch or label != f"{system}-{arch}":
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
        "Choose `macos-arm64` for Apple Silicon or `linux-x86_64` for Intel or AMD Linux. "
        "Verify the selected "
        "archive against `SHA256SUMS` before extracting it. The macOS builds "
        "are not notarized.\n"
    )
    changes = section[1].strip()
    return guidance + (f"\n{changes}\n" if changes else "")


def require_contents(directory: Path, expected: set[str]) -> None:
    if directory.is_symlink() or not directory.is_dir():
        raise ValueError(f"expected artifact directory {directory}")
    actual = {path.name for path in directory.iterdir()}
    if actual != expected:
        raise ValueError(
            f"{directory}: missing {sorted(expected - actual)}, unexpected {sorted(actual - expected)}"
        )


def checksums(archives: list[Path]) -> bytes:
    lines = []
    for archive in sorted(archives, key=lambda path: path.name):
        if archive.is_symlink() or not archive.is_file() or not archive.stat().st_size:
            raise ValueError(f"invalid release archive {archive}")
        with archive.open("rb") as stream:
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
        lines.append(f"{digest}  {archive.name}\n")
    return "".join(lines).encode("ascii")


def verify(tag: str, directory: Path) -> None:
    require_stable_tag(tag)
    # The first release also shipped Intel macOS and ARM64 Linux archives.
    platforms = PLATFORMS + ("macos-x86_64", "linux-arm64") if tag == "v0.33.6" else PLATFORMS
    names = {f"{name}-{tag}-{label}.tar.gz" for label in platforms for name in PROGRAMS}
    require_contents(directory, names | {"SHA256SUMS"})
    manifest = directory / "SHA256SUMS"
    expected = checksums([directory / name for name in names])
    if manifest.is_symlink() or not manifest.is_file() or manifest.read_bytes() != expected:
        raise ValueError("SHA256SUMS does not match the downloaded archives")
    print(f"Verified {len(names)} downloads for {tag} against SHA256SUMS")


def collect(tag: str, directory: Path) -> None:
    require_contents(directory, {f"native-{label}" for label in PLATFORMS})
    archives = []
    for label in PLATFORMS:
        host = directory / f"native-{label}"
        expected = {f"{name}-{tag}-{label}.tar.gz" for name in PROGRAMS}
        require_contents(host, expected)
        archives.extend(host / name for name in expected)

    sums = checksums(archives)
    bundle = directory / "bundle"
    bundle.mkdir()
    for archive in archives:
        shutil.copyfile(archive, bundle / archive.name)
    (bundle / "notes.md").write_text(release_notes(tag), encoding="utf-8")
    (bundle / "SHA256SUMS").write_bytes(sums)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("version").add_argument("tag", nargs="?")
    build = commands.add_parser("package")
    build.add_argument("tag")
    build.add_argument("platform", help="native host label, checked against the running system")
    build.add_argument("notices", type=Path)
    build.add_argument("out", type=Path)
    for command in ("collect", "verify"):
        subparser = commands.add_parser(command)
        subparser.add_argument("tag")
        subparser.add_argument("directory", type=Path)

    args = parser.parse_args()
    if args.command == "verify":
        verify(args.tag, args.directory)
        return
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
