---
name: bump-version
description: Use when bumping Telegram MCP Connector by patch, minor, major or an explicit version, repairing a version tag, or publishing or verifying its GitHub binary release.
---

# Bump Version

Synchronize the four first-party package versions and versioned internal path
dependencies, the workspace `Cargo.lock`, `CHANGELOG.md`, and `README.md`.
Preserve external dependency pins and unrelated work. Resolve the workspace
root with `git rev-parse --show-toplevel`, read `AGENTS.md`, and run Cargo
commands from there. The root manifest declares the virtual workspace and
`crates/telegram-connector/Cargo.toml` is the release version authority.

A normal stable bump includes a scoped version commit, the annotated `v<target>`
tag, publication of the workflow's GitHub Release and verification of its downloads.
Follow the user's limits. Branch pushes and merges still need their own scope.

| Request | Stopping point |
| --- | --- |
| Dry run | Report the plan without mutations |
| Local-only or no-push | Validate local changes without committing, tagging or publishing |
| Tag repair or tag-only | Verify the remote tag. A new stable tag automatically starts draft creation |
| Draft-only | Verify the built draft and leave it unpublished |
| Verify only | Inspect the requested existing release without mutations |
| Stable bump or authorized publication | Verify the public release and downloaded files |

Only stable `vMAJOR.MINOR.PATCH` tags trigger binary builds. For other versions
explain the tag-only result before proceeding. A request for binaries on an
unsupported version needs a separate release decision.

## Choose the target

Read the current version from **`[package].version` in `crates/telegram-connector/Cargo.toml`**. Take the
bump kind or exact target from the user's request; ask if neither was specified.
For a request to repair, publish or verify the current version, use the current
package version without incrementing it. For verification alone, go directly
to [binary releases](references/github-releases.md).
Apply normal SemVer patch/minor/major increments, resetting lower components.
For an existing prerelease and a relative bump, clarify the intended next version.
Validate an explicit target as a Cargo-compatible SemVer version. If already at
that target, inspect the release metadata and repair stale documentation before reporting
a no-op; also repair a missing remote tag. Preserve existing release dates and
Unreleased notes in this repair case; do not roll a second release. A lower version
needs an explicit downgrade request.
For an explicitly requested downgrade to an existing release, reuse its section
and date and preserve Unreleased notes instead of rewriting release history.

An explicit dry run reports the current/target versions and proposed changes to the release metadata, including the dated changelog section, notes to move, and README's
current-version line and changelog link, plus the planned commit and `v<target>`
tag, build, publication and verification steps. Do not edit files, run mutating Cargo commands, commit, create
tags, or push during a dry run.

## Apply and verify

1. Inspect `git status --short` and existing diffs for the four member manifests, `Cargo.lock`, `CHANGELOG.md`,
   and `README.md`. Read the Unreleased notes, existing version
   headings, and README's current-version line.
   Preserve unrelated edits; a dirty tree alone does not block a version bump.
   Resolve conflicting edits to the package version or an existing changelog section
   for the target version before making changes; never duplicate a version heading.
2. Set `[package].version` in all four member manifests. Update versioned
   path requirements for the first-party members, and run `cargo check
   --workspace` to synchronize the lockfile. Use `--offline` with cached
   dependencies. Preserve the external requirements, lock entries and Git pins.
3. For a new version, update `CHANGELOG.md`. Insert `## [<target>] - YYYY-MM-DD`
   immediately below `## [Unreleased]`, using the current local date unless the user
   supplied a date. Move the existing Unreleased notes under the target heading,
   preserving their categories, order, and wording; leave a fresh empty Unreleased
   section above it. Even when Unreleased is empty, add the dated target section
   without inventing release notes. An existing target section keeps its date and
   notes; resolve conflicting content instead of duplicating it. Preserve all
   historical sections and dates.
   For an already-matching package version, preserve Unreleased notes and reuse
   the target section/date. If that section is missing, add an empty dated section
   using the same date rule instead of moving Unreleased notes.
4. Update README's current package version and link to the target changelog heading:

   ```markdown
   Current package version: [<target>](CHANGELOG.md#<release-heading-anchor>).
   ```

   If the line is absent, add it near the introduction. Synchronize the tag
   in the release installation clone command with `v<target>`. Use the actual target
   section's date for the GitHub heading anchor, including when repairing an
   already-bumped version. Preserve historical references such as "Since version
   0.23.0" and protocol/dependency versions. A package bump does not establish that
   a tag or GitHub release has been published.
5. Inspect the member versions, internal requirements, lockfile entries,
   changelog section, and README current-version line/link. Confirm all four
   package identities and versions with locked Cargo metadata.
   Investigate dependency churn instead of including it in the bump. Confirm the
   date, transferred notes, and empty Unreleased section for a new bump. Run the
   bundled read-only consistency check from the project root. Check
   `python3 --version` first: it requires Python 3.11+. If the default is older,
   select an installed newer interpreter (for example `python3.14`) for this command:

   ```bash
   python3 .agents/skills/bump-version/scripts/check_version_docs.py .
   ```

   It checks the stdio member manifest and its local lockfile identity, the latest dated changelog section, and
   README's displayed version and exact local changelog link. Resolve diagnostics
   before completion; the command prints the expected README line when it differs.
   Only for an explicitly requested downgrade to an existing historical release,
   append `--allow-older-release`; keep the default first-release check for bumps.
6. Run `just check`, or the equivalent Rust gate from `AGENTS.md` if just is
   unavailable. Report failures accurately; do not claim the bump is verified
   until the gate passes.
7. Unless local-only/no-push was requested, follow
   [GitHub version tags](references/github-tags.md) to commit the scoped bump,
   create or reuse `v<target>`, push only that tag, and verify the remote commit.
   Complete any already-requested local merge before selecting the tag's commit.
   An already-bumped version with a missing tag still requires this step.
8. For a stable release, follow [binary releases](references/github-releases.md).
   Resume from the verified tag even if it already existed. A successful tag push
   alone leaves the release pending.

Report the version change, dated changelog and README link, files changed, checks,
tag and peeled commit, workflow link, release URL, publication state and download
verification result. Distinguish skipped or pending stages. A release is a no-op
only when the existing tag, public release and all downloads verify.
Example request: `Use $bump-version to bump the patch version.`
