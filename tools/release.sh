#!/bin/bash
set -euo pipefail

# Release the current state of develop:
#   0. Check required host tools (git/node/npm/pulumi/cargo/cargo-make/
#      cargo-audit/docker) and that the docker daemon is running.
#   1. Verify preconditions: clean tree, on develop (auto-switch from main),
#      develop not behind/diverged from origin/develop (being ahead is fine,
#      e.g. fresh update-packages.sh commits), main in sync with origin/main,
#      pulumi logged in and a stack selected. Stop if develop has nothing
#      that is not already on main (nothing to release).
#   2. Confirm the pulumi stack with the operator.
#   3. Audit dependencies via tools/audit.sh (report-only: findings never
#      block the release; a warning is repeated at the end).
#   4. Bump the patch version in pulumi/package.json and commit -- only if
#      the current version is already tagged. Otherwise the current version
#      has not been released yet (e.g. a previous run failed after the bump),
#      so it is reused.
#   5. Push develop.
#   6. Deploy: pulumi up --yes; npm run invoke '{}'.
#   7. Merge develop into main with --no-ff, push main.
#   8. Tag the release via tools/tag-version.sh.
#   9. Fast-forward develop to main and push.
#  10. Verify develop and main converged (local + origin).
#
# Failure policy: on any non-zero exit we stop in place. No rollback. The log
# shows which step failed so the operator can finish the release manually.
#
# Resumable: if a run fails during deploy/merge, re-run this script. The
# version is not bumped again (it is not tagged yet), and steps 5-9 are
# idempotent. A run that failed after merging into main but before tagging is
# not detected as pending (develop is already on main); finish it with
# tools/tag-version.sh.
#
# Usage: tools/release.sh [--dry-run] [--yes] [--check]

cd "$(git rev-parse --show-toplevel)"

dry_run=false
assume_yes=false
check_only=false
for arg in "$@"; do
    case "$arg" in
        --dry-run) dry_run=true ;;
        --yes|-y)  assume_yes=true ;;
        --check)   check_only=true ;;
        -h|--help)
            cat <<'EOF'
Usage: tools/release.sh [--dry-run] [--yes] [--check]

  Release the current develop: audit (report-only), bump the patch version
  if the current one is already tagged, push develop, deploy (pulumi up +
  invoke), merge develop into main, tag, and fast-forward develop.
  Run from develop (or main, which switches to develop) with a clean tree.

Options:
  --dry-run   Show what would happen without modifying any state.
              Runs `pulumi preview` instead of `pulumi up`, and echoes
              (without running) all git commit/push/merge/tag commands.
  --yes, -y   Skip all interactive confirmations (stack-name prompt,
              tag-push prompt). Use for unattended runs.
  --check     Only verify tools and preconditions (steps 0-1, without the
              nothing-to-release check), then exit. Leaves develop checked
              out. Used by update-and-release.sh to fail fast.
EOF
            exit 0
            ;;
        *)
            echo "Unknown option: $arg" >&2
            exit 1
            ;;
    esac
done

step() {
    echo
    echo "==> $*"
}

# In dry-run, prefix destructive commands with `echo` so the intent is
# visible but nothing happens.
run() {
    if $dry_run; then
        echo "DRY-RUN: $*"
    else
        "$@"
    fi
}

# Fail early with an actionable message if any required executable is missing.
require_tools() {
    local missing=()
    local tool
    for tool in "$@"; do
        if ! command -v "$tool" >/dev/null 2>&1; then
            missing+=("$tool")
        fi
    done
    if [[ ${#missing[@]} -gt 0 ]]; then
        echo "Error: required tool(s) not found on PATH: ${missing[*]}" >&2
        echo "Install them before running a release." >&2
        exit 1
    fi
}

# Return to the branch the operator started on. Used to keep dry-runs and
# no-op runs side-effect free (a real release intentionally ends on main).
restore_start_branch() {
    if [[ -n "${START_BRANCH:-}" ]] \
        && [[ "$(git symbolic-ref --short HEAD)" != "$START_BRANCH" ]]; then
        git checkout --quiet "$START_BRANCH"
    fi
}

# 0. Tooling ------------------------------------------------------------------

step "Checking required tools"
# Host-side executables the release flow shells out to (directly or via the
# helper scripts / pulumi program). The lambda bootstrap is cross-compiled
# inside Docker via `cargo make`, so cargo-make and docker are required too.
require_tools git node npm pulumi cargo cargo-make cargo-audit docker
echo "Tools present: git node npm pulumi cargo cargo-make cargo-audit docker"

# Docker must be running: `pulumi up` builds the lambda bootstrap in a
# container (lambda/Makefile.toml).
if ! docker info >/dev/null 2>&1; then
    echo "Error: docker daemon is not running or not reachable." >&2
    echo "Start Docker; the lambda bootstrap is built in a container during 'pulumi up'." >&2
    exit 1
fi

# Helper scripts this script drives must exist and be executable.
for helper in tools/audit.sh tools/tag-version.sh; do
    if [[ ! -x "$helper" ]]; then
        echo "Error: required helper not found or not executable: $helper" >&2
        exit 1
    fi
done

# 1. Preconditions ------------------------------------------------------------

step "Preconditions"

# Check the tree is clean before touching branches: a dirty tree would be
# dragged along by the develop checkout below.
if [[ -n "$(git status --porcelain --untracked-files=no)" ]]; then
    echo "Error: working tree is not clean" >&2
    exit 1
fi

# The release runs on develop. Sitting on main is a normal ready-state, so
# switch to develop transparently. Any other branch is refused.
#
# After the checkout, re-exec develop's copy of this script: bash reads a
# script incrementally, and the checkout may have replaced this very file on
# disk (main's copy is older whenever develop changed it). The checkout and
# exec are in one compound command, which bash parses fully before running.
if [[ "$(git symbolic-ref --short HEAD)" == "main" ]]; then
    echo "On main; switching to develop for the release..."
    git checkout --quiet develop
    RELEASE_START_BRANCH=main exec ./tools/release.sh "$@"
fi
START_BRANCH=${RELEASE_START_BRANCH:-$(git symbolic-ref --short HEAD)}
branch=$(git symbolic-ref --short HEAD)
if [[ "$branch" != "develop" ]]; then
    echo "Error: must be on develop or main (current: $START_BRANCH)" >&2
    exit 1
fi

echo "Fetching origin..."
git fetch origin --quiet --tags

# develop may be ahead of origin/develop (it is pushed in step 5), but must
# not be behind or diverged.
if ! git merge-base --is-ancestor origin/develop develop; then
    echo "Error: develop is behind or diverged from origin/develop" >&2
    echo "  local : $(git rev-parse develop)" >&2
    echo "  remote: $(git rev-parse origin/develop)" >&2
    exit 1
fi

# main must equal origin/main.
if [[ "$(git rev-parse main)" != "$(git rev-parse origin/main)" ]]; then
    echo "Error: main is out of sync with origin/main" >&2
    echo "  local : $(git rev-parse main)" >&2
    echo "  remote: $(git rev-parse origin/main)" >&2
    exit 1
fi

# Pulumi must be logged in (the `current` field in credentials.json is set
# by `pulumi login` and readable without contacting the backend).
creds_file="$HOME/.pulumi/credentials.json"
if [[ ! -f "$creds_file" ]]; then
    echo "Error: pulumi is not logged in (no $creds_file)." >&2
    echo "Run 'pulumi login <backend>' first." >&2
    exit 1
fi
backend=$(node -e "process.stdout.write(require('$creds_file').current || '')" 2>/dev/null || true)
if [[ -z "$backend" ]]; then
    echo "Error: pulumi is not logged in (credentials.current is empty)." >&2
    echo "Run 'pulumi login <backend>' first." >&2
    exit 1
fi

# Backend reachable + stack selected. `pulumi stack --show-name` exercises
# both, so a non-zero exit means one of them is broken; surface the raw
# error so the operator can tell which.
if ! stack=$(cd pulumi && pulumi stack --show-name 2>&1); then
    echo "Error: pulumi stack check failed (backend: $backend):" >&2
    echo "$stack" | sed 's/^/  /' >&2
    echo "Ensure the backend is reachable (e.g., AWS credentials for an S3" >&2
    echo "backend) and a stack is selected ('pulumi stack select <name>'" >&2
    echo "in pulumi/)." >&2
    exit 1
fi
if [[ -z "$stack" ]]; then
    echo "Error: no pulumi stack selected." >&2
    echo "Run 'pulumi stack select <name>' in pulumi/ first." >&2
    exit 1
fi

if $check_only; then
    echo "Preconditions OK (backend: $backend, stack: $stack)."
    exit 0
fi

# Nothing to release when every develop commit is already on main.
if git merge-base --is-ancestor develop main; then
    echo
    echo "develop has no commits that are not on main. Nothing to release."
    restore_start_branch
    exit 0
fi

# 2. Stack confirmation -------------------------------------------------------

echo
echo "Pulumi backend: $backend"
if $assume_yes; then
    echo "Pulumi stack:   $stack (auto-confirmed via --yes)"
else
    echo "Pulumi stack:   $stack"
    read -rp "Proceed? [y/N] " answer
    if [[ "$answer" != [yY] ]]; then
        echo "Aborted."
        restore_start_branch
        exit 1
    fi
fi

# 3. Audit (report-only) ------------------------------------------------------
#
# An advisory without an upstream fix must not block releases, so findings
# are only remembered and repeated at the end.

step "Auditing dependencies (report-only)"
if ./tools/audit.sh --strict; then
    audit_clean=true
else
    audit_clean=false
fi

audit_reminder() {
    if ! $audit_clean; then
        echo
        echo "WARNING: dependency audit reported findings (not blocking)."
        echo "         Review the 'Auditing dependencies' output above, or re-run tools/audit.sh."
    fi
}

# 4. Version bump -------------------------------------------------------------
#
# Bump only when the current version is already tagged (released). An untagged
# current version means an earlier run bumped it but did not finish, so it is
# reused rather than bumped twice.

current_version=$(node -p "require('./pulumi/package.json').version")
if git rev-parse -q --verify "refs/tags/v${current_version}" >/dev/null; then
    step "Bumping patch version in pulumi/package.json (v${current_version} is already tagged)"
    if $dry_run; then
        echo "DRY-RUN: would bump pulumi/package.json version from $current_version"
        new_version="$current_version"
    else
        # npm version patch updates package.json and package-lock.json and
        # prints "vX.Y.Z" on stdout. --no-git-tag-version skips the implicit
        # commit/tag so we control git ourselves.
        raw=$(cd pulumi && npm version patch --no-git-tag-version)
        new_version="${raw#v}"
        git add pulumi/package.json pulumi/package-lock.json
        git commit -m "chore: bump version to ${new_version}"
    fi
else
    new_version="$current_version"
    step "Releasing existing untagged version ${new_version} (no new bump)"
fi

# 5. Push develop -------------------------------------------------------------

step "Pushing develop"
run git push origin develop

# 6. Deploy -------------------------------------------------------------------

step "Deploying (pulumi up + invoke) on stack '$stack'"
if $dry_run; then
    ( cd pulumi && pulumi preview )
    echo "DRY-RUN: skipping npm run invoke"
else
    ( cd pulumi && pulumi up --yes )
    ( cd pulumi && npm run invoke '{}' )
fi

# 7. Merge develop into main (--no-ff) ----------------------------------------

step "Merging develop into main (--no-ff)"
run git checkout main
run git merge --no-ff develop -m "Merge branch 'develop'"
run git push origin main

# 8. Tag ----------------------------------------------------------------------

step "Tagging release"
tag_args=()
if $assume_yes; then
    tag_args+=(--yes)
fi
if $dry_run; then
    # tag-version.sh checks `branch == main`, but in dry-run we never
    # actually checked out main. Echo the intent instead.
    echo "DRY-RUN: would run tools/tag-version.sh ${tag_args[*]-} on main"
else
    ./tools/tag-version.sh "${tag_args[@]}"
fi

# 9. Sync develop to main -----------------------------------------------------

step "Fast-forwarding develop to main"
# main is develop + 1 merge commit, and origin/develop is an ancestor of
# main, so this is a fast-forward push, not a force-push.
run git branch -f develop main
run git push origin develop

# 10. Post-release verification -----------------------------------------------
#
# The release only counts as done if develop and main converged: main holds
# the merge commit and develop was fast-forwarded onto it. Confirm locally and
# on origin so a silent divergence (e.g. a dropped final push) can't pass for
# success.

step "Verifying develop == main"
if $dry_run; then
    echo "DRY-RUN: skipping post-release develop/main convergence check"
else
    dev_sha=$(git rev-parse develop)
    main_sha=$(git rev-parse main)
    if [[ "$dev_sha" != "$main_sha" ]]; then
        echo "Error: post-release develop and main differ locally" >&2
        echo "  develop: $dev_sha" >&2
        echo "  main   : $main_sha" >&2
        exit 1
    fi
    git fetch origin --quiet
    if [[ "$(git rev-parse origin/develop)" != "$main_sha" \
        || "$(git rev-parse origin/main)" != "$main_sha" ]]; then
        echo "Error: origin develop/main are not both at the released commit" >&2
        echo "  released      : $main_sha" >&2
        echo "  origin/main   : $(git rev-parse origin/main)" >&2
        echo "  origin/develop: $(git rev-parse origin/develop)" >&2
        exit 1
    fi
    echo "OK: local & origin develop and main are all at $main_sha"
fi

echo
if $dry_run; then
    restore_start_branch
    echo "Dry run complete."
else
    echo "Release ${new_version} complete."
fi
audit_reminder
