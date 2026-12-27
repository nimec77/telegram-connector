#!/usr/bin/env python3
"""Build an offline diagnostic telegram-api with the exact locked SDK plus the read hook.

The normal checkout, dependency cache, Cargo.lock and release targets are never rewritten.
Run from the connector checkout with a local Git checkout of the pinned grammers revision.
"""

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
PROBES = ROOT / "scripts" / "probes"
SDK = "https://codeberg.org/Lonami/grammers"
REVISION = "e61cf8585e1e9969ab81eda9fb4725a1500e2d86"


def prepare(path, sdk):
    source = path / "grammers"
    source.mkdir()
    # Export committed objects only. Never build from local SDK changes.
    with tempfile.TemporaryFile() as archive:
        subprocess.run(["git", "-C", sdk, "archive", REVISION], stdout=archive, check=True,
                       env=dict(os.environ, GIT_NO_LAZY_FETCH="1", GIT_NO_REPLACE_OBJECTS="1"))
        archive.seek(0)
        subprocess.run(["tar", "-xf", "-"], stdin=archive, cwd=source, check=True)
    # Keep the standard sender implementation. Only the isolated probe also
    # attaches a timestamp to the update that completed a socket read.
    sender = source / "grammers-mtsender" / "src"
    shutil.copytree(ROOT / "vendor" / "grammers-mtsender" / "src", sender, dirs_exist_ok=True)
    subprocess.run(["git", "apply", "--whitespace=error", PROBES / "grammers-socket-timing.patch"],
                   cwd=source, check=True)

    app = path / "app"
    app.mkdir()
    shutil.copytree(ROOT / "crates", app / "crates", ignore=shutil.ignore_patterns("target", ".git"))
    manifest = (ROOT / "Cargo.toml").read_text()
    # The exported SDK uses sibling paths already. Drop the workspace patch
    # in the copy because the source above now includes those same changes.
    override = f'[patch."{SDK}"]\ngrammers-mtsender = {{ path = "vendor/grammers-mtsender" }}\n'
    if manifest.count(override) != 1:
        raise ValueError("review the local sender override before building the timing probe")
    manifest = manifest.replace(override, "")
    for crate in ("grammers-client", "grammers-mtsender", "grammers-session"):
        expected = f'{crate} = {{ git = "{SDK}", rev = "{REVISION}" }}'
        if manifest.count(expected) != 1:
            raise ValueError(f"review the timing patch for the current {crate} pin")
        manifest = manifest.replace(expected, f'{crate} = {{ path = "../grammers/{crate}" }}')
    (app / "Cargo.toml").write_text(manifest)
    shutil.copyfile(ROOT / "rust-toolchain.toml", app / "rust-toolchain.toml")

    # The loopback fixture needs an existing transitive dependency directly.
    core = app / "crates" / "telegram-core"
    with (core / "src" / "streams" / "reader_tests.rs").open("a") as tests:
        tests.write("\n" + (PROBES / "socket_timing.rs").read_text())
    core_manifest = core / "Cargo.toml"
    transport = f'grammers-mtproto = {{ git = "{SDK}", rev = "{REVISION}" }}'
    if core_manifest.read_text().count(transport) != 1:
        raise ValueError("review the transport fixture pin")
    core_manifest.write_text(core_manifest.read_text().replace(
        transport, 'grammers-mtproto = { path = "../../../grammers/grammers-mtproto" }',
    ))
    # Convert only the source lines of this exact Git pin in the temporary lock.
    lock = (ROOT / "Cargo.lock").read_text()
    pin = f'source = "git+{SDK}?rev={REVISION}#{REVISION}"\n'
    if lock.count(pin) != 7:  # grammers-mtsender already uses the reviewed local path
        raise ValueError("unexpected SDK package set")
    lock = lock.replace(pin, "")
    (app / "Cargo.lock").write_text(lock)
    return app


def api_executable(messages):
    # An explicit build.target adds a target directory even for the host triple.
    paths = set()
    for line in messages.splitlines():
        message = json.loads(line)
        if message.get("reason") != "compiler-artifact":
            continue
        target = message["target"]
        if target["name"] == "telegram-api" and "bin" in target["kind"] and message.get("executable"):
            paths.add(Path(message["executable"]))
    if len(paths) != 1:
        raise SystemExit("Expected one telegram-api executable from Cargo.")
    path = paths.pop()
    if not path.is_file():
        raise SystemExit(f"Cargo reported a missing telegram-api executable: {path}")
    return path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("sdk", type=Path, help="local grammers Git checkout")
    parser.add_argument("--release", action="store_true", help="build the probe with release optimizations")
    args = parser.parse_args()
    target = ROOT / "target" / "socket-timing"
    env = dict(os.environ, CARGO_NET_OFFLINE="true", RUSTUP_AUTO_INSTALL="0", CARGO_TARGET_DIR=str(target))
    with tempfile.TemporaryDirectory(prefix="connector-timing-") as directory:
        app = prepare(Path(directory), args.sdk.resolve(strict=True))

        def cargo(command, *flags, stdout=None):
            return subprocess.run(["cargo", command, "--offline", "--locked", *flags],
                                  cwd=app, env=env, check=True, stdout=stdout)

        cargo("test", "-p", "telegram-core", "--lib", "streams::reader")
        cargo("test", "-p", "telegram-api", "--lib", "service::group_")
        build = cargo("build", "-p", "telegram-api", "--bin", "telegram-api",
                      "--message-format=json-render-diagnostics",
                      *(["--release"] if args.release else []), stdout=subprocess.PIPE)
    print(api_executable(build.stdout))


if __name__ == "__main__":
    main()
