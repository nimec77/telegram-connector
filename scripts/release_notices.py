#!/usr/bin/env python3
"""Write notices for the three native release builds after cargo fetch --locked."""

import json
from pathlib import Path
import re
import subprocess
import sys


RELEASE_BUILDS = (
    ("-p", "telegram-connector", "--bin", "telegram-mcp"),
    ("-p", "telegram-api", "--bin", "telegram-api", "--features", "service"),
    ("-p", "telegram-mcp-http", "--bin", "telegram-mcp-http"),
)
NOTICE_DIR = Path(__file__).resolve().parent / "notices"
CRATES_IO = "registry+https://github.com/rust-lang/crates.io-index"
GRAMMERS = "git+https://codeberg.org/Lonami/grammers?"
LICENSE_NAME = re.compile(r"^(?:licen[cs]e|copying|unlicense)(?:$|[._-])", re.I)
NOTICE_NAME = re.compile(r"^(?:notice|copyright|authors)(?:$|[._-])", re.I)

# These crates omit the repository license from their published archives.
# The copied files come from each crate's .cargo_vcs_info.json revision.
UPSTREAM_LICENSES = {
    **{
        (name, "0.10.0"): (
            "tursodatabase/libsql", "d8bc862d20bedc72945a1da27c8b7045414c0261",
            "libsql-LICENSE.md",
        )
        for name in ("libsql", "libsql-ffi", "libsql-sys")
    },
    # The LICENSE.md blob is identical at these objc2 revisions.
    **{
        (name, version): ("madsmtm/objc2", revision, "objc2-LICENSE.md")
        for name, version, revision in (
            ("objc2", "0.6.5", "d7d2fa23ceaa5e6096c923b081040e5d81b3b9df"),
            ("block2", "0.6.2", "b4167b582b2f75f9a1be75495c41b765344fd03c"),
            ("objc2-encode", "4.1.0", "8d214f5477365ffcbcbb7de058c86ed9a518efb7"),
            ("objc2-core-foundation", "0.3.2", "7b1abfd750a2cacaea71d6a56ecfb83cb7de560b"),
            ("objc2-foundation", "0.3.2", "7b1abfd750a2cacaea71d6a56ecfb83cb7de560b"),
        )
    },
}


def cargo_json(*args):
    result = subprocess.run(
        ["cargo", *args, "--locked", "--offline"], check=True,
        stdout=subprocess.PIPE, timeout=120,
    )
    return json.loads(result.stdout)


def release_dependencies():
    # Metadata locates manifests even for dependencies enabled only by a build's features.
    metadata = cargo_json("metadata", "--format-version", "1", "--all-features")
    packages = {package["id"]: package for package in metadata["packages"]}
    package_ids = set()
    # The pinned nightly's unit graph uses each binary's actual build selection
    # and reports exact Cargo IDs, including build dependencies and proc macros.
    for build in RELEASE_BUILDS:
        graph = cargo_json("build", "--release", "--unit-graph", "-Z", "unstable-options", *build)
        if graph["version"] != 1 or not graph["roots"]:
            raise ValueError("unexpected Cargo unit graph format")
        package_ids.update(unit["pkg_id"] for unit in graph["units"])
    external_ids = package_ids - set(metadata["workspace_members"])
    external = [packages[package_id] for package_id in external_ids]
    return sorted(external, key=lambda package: (package["name"], package["version"], package["id"]))


def package_notices(package):
    name, version = package["name"], package["version"]
    source = package["source"] or ""
    root = Path(package["manifest_path"]).resolve().parent
    checkout = root.parent if source.startswith(GRAMMERS) else root
    files = {}
    has_license = False
    for path in sorted(root.rglob("*")):
        is_license = LICENSE_NAME.match(path.name)
        if not (is_license or NOTICE_NAME.match(path.name)):
            continue
        if path.suffix.lower() in {".rs", ".c", ".h"} or not path.is_file():
            continue
        files[path] = path.relative_to(root).as_posix()
        if is_license and path.parent == root:
            has_license = True

    if package["license_file"]:
        path = root / package["license_file"]
        files[path] = package["license_file"]
        has_license = True
    if checkout != root:
        for filename in ("LICENSE-APACHE", "LICENSE-MIT"):
            files[checkout / filename] = f"Upstream repository {filename}"
        has_license = True

    upstream = UPSTREAM_LICENSES.get((name, version))
    if not has_license and source == CRATES_IO and upstream:
        repository, revision, filename = upstream
        files[NOTICE_DIR / filename] = f"https://github.com/{repository}/blob/{revision}/LICENSE.md"
        has_license = True
    # This published crate carries its entire MIT notice in the Rust source header.
    if not has_license and source == CRATES_IO and (name, version) == ("qrcodegen", "1.8.0"):
        files[NOTICE_DIR / "qrcodegen-1.8.0-LICENSE.txt"] = "src/lib.rs (license header)"
        has_license = True
    if not has_license:
        raise ValueError(f"{name} {version} has no primary license file")

    lines = [f"=== {name} {version} ===\n"]
    if package["license"]:
        lines.append(f"Cargo license declaration: {package['license']}\n")
    if package["repository"]:
        lines.append(f"Upstream: {package['repository']}\n")
    if source == CRATES_IO:
        lines.append(f"Source archive: https://static.crates.io/crates/{name}/{name}-{version}.crate\n")
    elif source:
        lines.append(f"Cargo source: {source}\n")
    for path, label in files.items():
        resolved = path.resolve()
        if path.parent != NOTICE_DIR and not resolved.is_relative_to(checkout):
            raise ValueError(f"{name} {version} has a notice outside its source tree: {label}")
        content = resolved.read_text(encoding="utf-8")
        if not content.strip():
            raise ValueError(f"{name} {version} has an empty notice: {label}")
        lines.extend((f"\n--- {label} ---\n", content))
        if not content.endswith("\n"):
            lines.append("\n")
    return "".join(lines)


def main():
    try:
        notices = [
            "Third-party notices\n\n"
            "Native release builds for telegram-mcp, telegram-api and telegram-mcp-http, "
            "including build dependencies.\n"
        ]
        for package in release_dependencies():
            notices.append(package_notices(package))
        sys.stdout.buffer.write("\n".join(notices).encode("utf-8"))
    except (KeyError, OSError, ValueError, subprocess.SubprocessError) as error:
        print(f"release notices: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
