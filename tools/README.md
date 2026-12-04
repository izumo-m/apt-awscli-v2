# tools/

Repository maintenance scripts. All scripts are bash, use `set -euo pipefail`,
and run from anywhere in the repo (they `cd` to the git toplevel themselves).

## Release flow overview

| Script | Purpose |
|---|---|
| `update-packages.sh` | Update dependencies and commit (no push, no release) |
| `release.sh` | Audit, version bump, deploy, merge to `main`, tag |
| `update-and-release.sh` | Both of the above, in order |

Use `release.sh` alone to release changes already on `develop` (e.g. manual
fixes) without updating dependencies.

## `update-and-release.sh`

Full dependency-update + release flow. Run from `develop` (or from `main` —
it switches to `develop` automatically) with a clean tree.

```bash
tools/update-and-release.sh           # interactive
tools/update-and-release.sh --dry-run # show what would happen
tools/update-and-release.sh --yes     # skip all confirmation prompts
```

Steps:

1. `release.sh --check` — verify tools and preconditions first, so nothing is
   updated when the release could not proceed anyway.
2. `update-packages.sh` — update deps and create per-subproject commits.
3. `release.sh` — release `develop`. If nothing is pending (no new updates and
   no earlier unreleased commits), it stops with "Nothing to release".

If nothing was released and you started on `main`, it switches back to `main`.

## `release.sh`

Release the current state of `develop`. Run from `develop` (or from `main` —
it switches to `develop` automatically) with a clean tree.

```bash
tools/release.sh           # interactive
tools/release.sh --dry-run # show what would happen (pulumi preview, no git writes)
tools/release.sh --yes     # skip all confirmation prompts
tools/release.sh --check   # verify tools and preconditions only
```

Steps:

0. Check the required host tools are installed
   (`git`, `node`, `npm`, `pulumi`, `cargo`, `cargo-make`, `cargo-audit`,
   `docker`) and that the Docker daemon is running.
1. Verify a clean tree; auto-switch from `main` to `develop` (any other branch
   is rejected); verify `develop` is not behind or diverged from
   `origin/develop` (being ahead is fine), `main` equals `origin/main`, Pulumi
   is logged in, and a stack is selected in `pulumi/`. If every `develop`
   commit is already on `main`, stop: nothing to release.
2. Prompt with the selected stack name (`Pulumi stack: <name>. Proceed? [y/N]`).
3. Run `audit.sh` to check for known vulnerabilities. Findings are
   **report-only**: the release continues and a warning is repeated at the
   end, so an advisory without an upstream fix never blocks a release.
4. If the version in `pulumi/package.json` is already tagged, bump the patch
   version (and `package-lock.json`) and commit as
   `chore: bump version to X.Y.Z`. If it is not tagged yet (an earlier run
   bumped it but failed), reuse it.
5. Push `develop`.
6. `pulumi up --yes` then `npm run invoke '{}'` from `pulumi/`. The Lambda
   bootstrap is rebuilt automatically inside Docker (via `cargo make`) when
   `lambda/` sources change (see `pulumi/src/check-and-build.ts`).
7. Merge `develop` into `main` with `--no-ff` and push `main`.
8. Tag the release via `tag-version.sh`.
9. Fast-forward `develop` to `main` and push.
10. Verify `develop` and `main` converged — identical locally **and** on
    `origin` — so a dropped final push can't pass for success.

**Failure policy:** on any error the script stops in place. No rollback. The
log indicates which step failed. Re-running resumes: the version is not
bumped again while it is untagged, and steps 5–9 are idempotent. A run that
failed after merging into `main` but before tagging is not detected as
pending; finish it with `tag-version.sh`.

## `update-packages.sh`

The dependency-update part of the release flow. Run from `develop` with a
clean tree. It commits locally only; push and release with `release.sh`.

```bash
tools/update-packages.sh                          # update + test + commit
tools/update-packages.sh --dry-run                # show what would change
tools/update-packages.sh --skip-tests             # skip per-project tests
```

For each of `cloudflare/`, `pulumi/`, `lambda/` (in that order), runs the
package-manager update, runs a sanity check if anything changed
(`wrangler --version`, `npm run build && npm test`, `cargo test`), then
commits the changed lockfiles/manifests as `chore(<project>): ...`.

Exits 0 with `"No updates available."` if no subproject changed.

## `audit.sh`

Check dependencies for known vulnerabilities: `npm audit` in `cloudflare/`
and `pulumi/`, `cargo audit` ([RustSec](https://rustsec.org/)) in `lambda/`.
Requires `cargo-audit` (`cargo install cargo-audit --locked`); without it the
Rust audit is skipped with a warning.

```bash
tools/audit.sh          # report findings + summary; always exits 0
tools/audit.sh --strict # exit 1 if any audit reports findings or fails to run
```

Advisories that do not apply to this project are ignored in
`lambda/.cargo/audit.toml` (see `lambda/README.md` → Security Audit).

## `tag-version.sh`

Create and push a git tag from `pulumi/package.json` version. Must be run on
`main`. Used by `release.sh` but can also be invoked directly.

```bash
tools/tag-version.sh           # creates vX.Y.Z and pushes to origin
tools/tag-version.sh --dry-run # show the tag name only
tools/tag-version.sh --yes     # skip the push confirmation prompt
```

## `get-versions.sh`

List upstream AWS CLI v2 / Session Manager Plugin release tags from GitHub.
Used by the Lambda's version logic and useful for manual lookup.

```bash
tools/get-versions.sh                          # both tools
tools/get-versions.sh aws-cli                  # AWS CLI only
tools/get-versions.sh session-manager-plugin   # SMP only
tools/get-versions.sh --all                    # include aws-cli v1.x
```

Output is tab-separated: `<tool>\t<version>\t<datetime>`.
