# Publish and verify binary releases

Use the `gh` skill and CLI. Set `repo` to the verified GitHub `OWNER/REPO`,
`tag` to the stable tag and `sha` to its verified commit from [GitHub version
tags](github-tags.md). Work from the repository root. Use an account with write
access for drafts. A read-only account can miss an existing draft.

## Find the matching build

For a new tag, the [workflow](../../../../.github/workflows/release.yml) builds
and creates the draft. Let it finish. Creating a parallel release would block it.

```bash
gh run list -R "$repo" --commit "$sha" --event push --limit 30 \
  --json databaseId,headBranch,headSha,workflowName,status,conclusion,url
```

Match **both** the exact tag in `headBranch` and the commit in `headSha`.
Check **Binary releases**, **CI** and **Security and dependency policy**.
Allow for scheduling delay. Poll every 30–60 seconds until all three succeed
or a run fails, with a 90-minute overall limit. Check the binary run's jobs
with `gh run view "$run" -R "$repo" --json jobs,url` for four successful
packages, collection and draft creation. A manual build produces artifacts only.

On failure, inspect `gh run view "$run" -R "$repo" --log-failed` and the
release state. Retry transient failures on the original run only after checking
for a partial draft. Follow the [recovery guide](../../../../docs/maintenance.md#recover-a-failed-run).
Preserve existing assets and tags. Report a missing workflow, timeout, unresolved
failure or incomplete draft as pending with the run URL and reason.

## Verify the draft and publish

Inspect the exact tag, including for an existing tag or a resumed operation.

```bash
gh release view "$tag" -R "$repo" --json tagName,isDraft,isPrerelease,url,publishedAt,assets,body
```

For an already public release or a verify-only request, skip edits and verify
the existing state below. A verify-only request for a draft reports draft status.
For publication, require a matching stable draft, successful runs and appropriate
release notes. Review the [distribution checklist](../../../../docs/maintenance.md#prepare-and-review-a-release).
Use a fresh directory per download. Stop on any failed command or mismatch.

```bash
work=$(mktemp -d)
gh run download "$run" -R "$repo" -n release-bundle -D "$work/build"
gh release download "$tag" -R "$repo" -D "$work/draft"
python3 scripts/release.py verify "$tag" "$work/draft"
cmp "$work/build/SHA256SUMS" "$work/draft/SHA256SUMS"
```

For draft-only work stop here. Immediately before publication confirm the remote
tag still peels to `$sha` and the release is still the intended draft. Publish once.

```bash
gh release edit "$tag" -R "$repo" --draft=false
```

If the edit times out or fails, inspect GitHub again before retrying. Never
recreate, overwrite or delete a release to resolve an ambiguous result.

## Verify availability

Require the repository to be public, the tag to resolve to the expected commit
and the release to have the exact tag, `isDraft=false`, `isPrerelease=false`,
a publication timestamp and a release URL. Check every asset is uploaded.
Use a new temporary directory for an existing release. Allow a short bounded
retry for download propagation. Prefer a read-only account for public checks.

```bash
gh release view "$tag" -R "$repo" --json tagName,isDraft,isPrerelease,publishedAt,url,assets
gh release download "$tag" -R "$repo" -D "$work/public"
python3 scripts/release.py verify "$tag" "$work/public"
```

For a new publication also compare the public `SHA256SUMS` with the verified
draft's copy. The verifier expects exactly three programs for each of four
platforms and a checksum file. It hashes the actual downloads. Report a public
release with failed checks as published but unverified, with the failing step.
