# Binary releases on GitHub

## Goal

People can download one ready-built program from GitHub Releases without installing Rust.
Provide separate tarballs for `telegram-mcp`, `telegram-api` and `telegram-mcp-http` on
Apple Silicon, Intel macOS, and GNU/Linux on x86-64 and ARM64. Authentication and
hosted deployment remain explicit user steps. Keep the source installation path.

## Approaches

- **Selected** — Build on a version tag and prepare a draft. This fits the existing
  annotated tag push, gives maintainers a review point and keeps publication separate.
- Manual-only drafting can backfill older versions but adds a step to every bump and
  requires building old code with newer release logic.
- Immediate publication saves the final click but bypasses the current publication decision.

## Design

Use a GitHub Actions matrix on four native hosts. Target macOS 15 and Ubuntu 22.04
as build and smoke-test environments. Older systems are outside the tested matrix.
Validate stable `vMAJOR.MINOR.PATCH`
against the connector and the other release metadata. Build the tagged commit with
the repository toolchain and locked dependencies, isolating each package to keep the
gateway free of service features. Run the extracted programs' help commands without
credentials. Use an allowlist of the executable, relevant setup material and third-party
notices. Each archive has one directory named like `telegram-mcp-v1.2.3-macos-arm64`.

Collect all twelve archives and generate `SHA256SUMS`. Manual dispatch exercises the
same build and verification without a release. Only the tag push can reach the job
with release write permission. Check the remote tag still points at the build, refuse
existing releases, and create a draft with download guidance and version notes. A failed
build must leave no draft. A failed upload may leave a partial draft for explicit
maintainer recovery. Check CI, security results, notices and assets before publication.

## Scope and checks

No deployment, first-party license selection, signing identity, notarization, packaging
for other platforms, version bump, tag move or live publication. Document the OS
baselines, unsigned downloads, checksums, configuration and recovery. Test packaging
and failure cases offline, lint Actions and exercise the local macOS build. Hosted
execution and distribution review remain separate. Runner selection and internal
script interfaces are implementation decisions.
