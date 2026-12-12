# Binary releases implementation plan

> **For agentic workers:** Use superpowers:executing-plans to implement this plan task by task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal** — Produce three individually downloadable executables for each of four native hosts.

**Architecture** — Read-only builds smoke-test archives. A collector verifies the full set,
then a separate tag-only job uses GitHub CLI to create a draft.

**Tech stack** — GitHub Actions, pinned Rust, Cargo, Python standard library and gh.

**Spec** — [Binary releases](../specs/2026-12-12-binary-releases-design.md)

## Global constraints

Use macOS 15 and Ubuntu 22.04 on x86-64 and ARM64. Keep the version authority,
locked per-package builds and separate publication step. Never tag or upload locally.

## Review focus

1. A wrong tag or mixed versions must fail before any build.
2. A config, session or symlink in a build directory must never enter an archive.
3. An unusable executable must fail the extracted help check.
4. Missing or extra files must block the draft, even on reruns.
5. A moved tag, existing release or manual run must never create a draft.

### Task 1 — Package native executables

Files are `scripts/release.py`, `scripts/test_release.py`, `scripts/release_notices.py`,
its tests and any checked-in third-party notices needed for the locked dependencies.

- [ ] Test first with temporary executable fixtures. Require correct program, mode,
      help, documentation and notices. Reject wrong tags, versions, links and bad exits.
- [ ] Run `python3 -m unittest discover -s scripts -p 'test_release*.py'` and confirm failure.
- [ ] Implement `release.py version [TAG]` and `release.py package TAG PLATFORM NOTICES OUT`.
      Use the existing version checker, `target/release`, `tarfile` and bounded subprocesses.
      Generate notices on stdout with `python3 scripts/release_notices.py` after Cargo fetch.
- [ ] Repeat the tests, run all three macOS builds and verify archive contents before commit.

### Task 2 — Collect artifacts and prepare drafts

Files are the release helper and tests above, `.github/workflows/release.yml` and CI.

- [ ] Fail tests for missing/extra assets, wrong tags, empty version notes and collisions.
- [ ] Implement `release.py collect TAG DIR` for exact file names, SHA-256 and version notes.
      Verify remote tag and release state before `gh release create --draft --verify-tag`.
- [ ] Configure the matrix, manual artifact-only path and restricted draft job.
      Run Python fixtures in CI. Verify manual and tag conditions, test remote cases with
      a fake CLI, run actionlint and inspect job permissions before commit.

### Task 3 — Installation and operations

Files are README, CHANGELOG, hosted, maintenance and contributor guides.

- [ ] Document selection, checksums, setup, compatibility, review and failure recovery.
- [ ] Run the installation commands in a temporary directory with real macOS archives,
      skipping interactive login. Run offline `just check`, inspect the diff and commit.
- [ ] Obtain independent review and repeat affected checks after corrections.
