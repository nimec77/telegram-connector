# Dependency and toolchain maintenance

Normal CI checks Linux and macOS with `nightly-2026-12-09`. It fetches the locked
workspace graph, then runs formatting, workspace Clippy, tests, rustdoc, release
builds, isolated member builds, and the gateway dependency check. It also runs
the offline stdio process and client probes and the hosted account page fixture.
The scheduled and manually triggered floating-nightly workflow runs separately.
Windows runtime support remains unverified. [Check commands](conventions.md#formatting-and-quality-gate)
Action revisions are immutable and reviewed; checkout uses Node24 and requires
runner >=2.327.1 (hosted runners provide the runtime). Credentials are not persisted.
Pull request workflows use only `contents: read`. The only job that requests
`contents: write` is the tag-triggered release draft job.

Security runs on pushes, PRs, a weekly schedule and manual dispatch. It installs
cargo-audit 0.22.0 and cargo-deny 0.20.2 with locked tool dependencies. Fresh audit
fails vulnerabilities, unsoundness and yanks; no advisory exception is currently
approved. Any future exception must identify the advisory, affected scope, reason,
named owner, expiry and tracking issue. Offline compile checks do not replace fresh
advisory data.

The workspace uses rmcp 3.13.0 from crates.io with default features disabled.
The production stdio connector selects `base64`, `macros`, and `server`. Its
loopback fixture adds
`transport-streamable-http-server` in dev dependencies. The production gateway
selects `server` and `transport-streamable-http-server` directly. For SDK
updates, verify the complete workspace graph stays Chrono-free and repeat the
stdio and Streamable HTTP conformance checks.
[SDK dependency](dependency-status.md#published-rmcp-sdk)

`cargo deny --locked check sources advisories` checks the entire graph.
The source policy allows crates.io and the pinned Codeberg grammers repository.
The SDK crates move together after review of upstream commits, TL changes,
peer/session fixtures and wire tests. The [reviewed sender patch](../vendor/grammers-mtsender/README.md)
uses the exact upstream pin and is selected by Cargo in every standard build.
The policy checker binds the local distribution to its reviewed digest and
origin and checks its license as an external package. The core's loopback tests
also use the pinned transport directly. Recheck the diagnostic overlay and
release notices when updating the sender.

`python3 scripts/check_dependency_policy.py` reads complete locked Cargo metadata
(including dev/build/platform packages). The checker recognizes first-party packages
by exact reviewed names, manifest paths under `crates/`, and membership in this
checkout's virtual workspace. First-party licensing remains unassigned. Every
external package needs a reviewed source and full license declaration in
`dependency-policy.json`.
This is a declaration policy, not a source-text license or distribution-compliance
scanner. Full expressions are reviewed as a whole, including Unicode obligations;
the helper does not split AND/OR expressions. Selected alternatives are recorded
for review. Existing option-ext 0.2.0 has a version-scoped MPL-2.0 exception owned by
nimec77, expiring 2027-01-31; it does not authorize arbitrary copyleft dependencies.
The flate2 backend zlib-rs 0.6.8 has an equally exact Zlib declaration exception,
with the same owner/expiry and retained origin/notice obligations. This does not
approve Zlib for arbitrary packages. The jsonschema development validator adds exact
borrow-or-share 0.2.4 MIT-0 and foldhash 0.2.0 Zlib exceptions with the same owner/expiry;
their published notices were reviewed and do not broaden global license choices.
Hosted HTTPS verifies certificates with the reviewed Rustls dependency chain.
The pinned aws-lc-sys 0.47.0 and webpki-root-certs 1.0.12 declarations have exact
exceptions expiring 2027-01-31. Retain the bundled crypto source notices and
make the CDLA agreement text available with shared trust-anchor data.

All packages from an allowed Git repository must use one full revision.

Run policy fixtures with `python3 -m unittest discover -s scripts -p
test_dependency_policy.py`. They reject unlicensed external/path packages,
unreviewed combined obligations, wrong roots/incomplete graphs, unpinned or
unexpected Git sources, mismatched revisions and out-of-scope/expired exceptions.
`--metadata PATH` checks previously captured complete metadata; `--offline` is for
cached local checks and does not make an advisory scan fresh.

Dependabot groups rmcp and rmcp-macros updates, compatible registry patches, and
minor updates for selected stable-major dependencies. GitHub Actions have a
separate weekly schedule. Review grammers revision changes manually. Incompatible
updates stay individual. Auto-merge and write-token update workflows are disabled.

The workflow linter is actionlint 1.7.12; its Linux release archive SHA256 is pinned
in CI. Primary references: [checkout v7.0.1](https://github.com/actions/checkout/releases/tag/v7.0.1),
[rust-toolchain pin](https://github.com/dtolnay/rust-toolchain/commit/683b588c487a69d01f6c6ddf40f036ff682cc2c8),
[dated nightly manifest](https://static.rust-lang.org/dist/2026-12-09/channel-rust-nightly.toml),
[cargo-deny](https://github.com/EmbarkStudios/cargo-deny/releases/tag/0.20.2),
[actionlint](https://github.com/rhysd/actionlint/releases/tag/v1.7.12).

Local tool/config validation is separate from hosted execution. Agent acceptance uses
native macOS checks; Linux setup/execution is owner-managed and does not block it.
The existing CI matrix remains configured for both platforms. If a hosted run is
performed later, record its actual platform and installed versions separately;
configuration alone does not prove a workflow ran or a live session migrated.

## Binary releases

The [Binary releases workflow](../.github/workflows/release.yml) prepares downloads
for [GitHub Releases](https://github.com/nimec77/telegram-connector/releases).
The [installation guide](../README.md#installation) explains the file names.

### Test the process

Once the workflow is on the default branch, select **Actions → Binary releases →
Run workflow**, choose the revision and start a run. A manual run produces an
Actions artifact named `release-bundle` with the archives, `SHA256SUMS` and
`notes.md`. It cannot create or change a release, even when run on a tag.
Artifacts are retained for seven days. Branch tests use the package version in
their filenames and may include untagged changes. Keep these separate from
published downloads.

For a local check on Apple Silicon, start in the workspace root with Python 3.11.4+
and the pinned nightly. Run the three [isolated binary builds](conventions.md#hosted-verification)
after fetching the locked dependencies. Use a fresh output directory for each run.

```sh
python3 -B -m unittest discover -s scripts -p 'test_release*.py'
tag=$(python3 scripts/release.py version)
work=$(mktemp -d)
python3 scripts/release_notices.py > "$work/notices.txt"
python3 scripts/release.py package "$tag" macos-arm64 "$work/notices.txt" "$work/dist"
```

### Prepare and review a release

1. Use the [version-bump workflow](codex.md#version-bump-skill) to push a new
   annotated `vMAJOR.MINOR.PATCH` tag. Only tags whose commits contain the workflow
   can trigger builds. Existing tags stay in place. The workflow checks the
   tag against all four package versions and versioned internal dependencies.
   It also checks the connector lock entry, README and dated changelog section.
   The release notes include that section's text when present.
2. Check the two native builds on macOS 15 ARM64 and Ubuntu 22.04 x86-64.
   Each uses `rust-toolchain.toml`, fetches the locked dependencies,
   then builds each binary separately offline. Each archive is unpacked and
   tested with `--help`. The connector also reports its version. These checks
   require no Telegram credentials, configuration, signing keys or live sessions.
3. After collection, the draft job verifies the checksums, checks the remote
   tag commit, and refuses any existing draft or published release for that tag.
   It uses the job's GitHub token with no source checkout. Check the draft's
   six archives and `SHA256SUMS`, the release notes and the separate CI and
   security runs for the same commit. CI and security run independently of
   draft creation.
4. Review distribution terms and notices before publication. Each archive
   includes `THIRD-PARTY-NOTICES.txt` for the combined native build graphs,
   including build dependencies. The generator collects packaged license and
   notice files and supplements missing texts from [pinned upstream copies](../scripts/notices/).
   Check dependency updates for new or changed notices, including source headers
   and the Apple SDK considerations in the objc2 notice. First-party licensing
   remains unassigned. This collection does not establish distribution clearance.
5. A normal stable `$bump-version` run follows the
   [release procedure](../.agents/skills/bump-version/references/github-releases.md)
   to publish the verified draft and download the public files again. For a
   manual release, select **Publish release** after review. Download the seven
   assets into a fresh directory and run `python3 scripts/release.py verify
   vX.Y.Z DIRECTORY` from the matching workspace. Checksums detect corrupted
   downloads. They provide no independent publisher signature. Verification of
   `v0.33.6` still requires all 12 original archives and `SHA256SUMS`.

### Recover a failed run

Retry a transient build failure from the original tag run. If the upload failed,
inspect GitHub Releases first. A draft may already exist with only some files.
Review its contents before deciding whether to complete it from the same run's
`release-bundle` or discard the incomplete draft and rerun. Preserve the tag
and any existing published assets. If source or workflow changes are needed,
fix them on a branch and prepare a new version.
