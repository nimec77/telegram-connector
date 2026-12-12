# Publish and verify binary releases

Use the `gh` skill and CLI. Set `repo` to the verified GitHub `OWNER/REPO`,
`tag` to the stable tag and `sha` to its verified commit from [GitHub version
tags](github-tags.md). Work from the repository root. Use an account with write
access for drafts. A read-only account can miss an existing draft.

For an existing public release, go directly to **Verify availability**, even if
the original workflow artifacts have expired. For verify-only, inspect the
requested tag and release without any edits or reruns. If it is a draft,
verify its downloads and report that it is unpublished.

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
with `gh run view "$run" -R "$repo" --json jobs,url` for successful
`macos-arm64` and `linux-x86_64` builds, collection and draft creation.
A manual build produces artifacts only.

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
retry for download propagation. Use the public browser URLs without credentials
to check that ordinary users can download the assets. Run with Bash and stop
on any failed command. Check that the URLs match the repository, tag and
expected filenames before downloading. Expect six archives plus `SHA256SUMS`.
Only `v0.33.6` also includes `macos-x86_64` and `linux-arm64`, for 12 archives
plus `SHA256SUMS`.

```bash
gh release view "$tag" -R "$repo" --json tagName,isDraft,isPrerelease,publishedAt,url,assets
gh release view "$tag" -R "$repo" --json assets --jq '.assets[].url' > "$work/urls"
mkdir "$work/public"
while IFS= read -r url; do
  curl -q --fail --silent --show-error --location --proto '=https' --max-time 180 \
    --output "$work/public/${url##*/}" "$url" || exit 1
done < "$work/urls"
python3 scripts/release.py verify "$tag" "$work/public"
```

For a new publication also compare the public `SHA256SUMS` with the verified
draft's copy. The verifier hashes the actual downloads and checks for all three
programs on each platform for that tag. Report a public
release with failed checks as published but unverified, with the failing step.
