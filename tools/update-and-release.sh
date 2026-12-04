#!/bin/bash
set -euo pipefail

# Full maintenance flow: update dependencies, then release.
#   1. tools/release.sh --check: verify tools and preconditions up front
#      (switches from main to develop), so nothing is updated when the
#      release could not proceed anyway.
#   2. tools/update-packages.sh: update deps and commit per subproject.
#   3. tools/release.sh: audit, version bump, push, deploy, merge, tag, sync.
#      If neither this run nor earlier work left commits on develop that are
#      not on main, it stops with "Nothing to release".
#
# Each step can also be run on its own; use release.sh directly to release
# develop without updating dependencies (e.g. after manual fixes).
#
# Usage: tools/update-and-release.sh [--dry-run] [--yes]

cd "$(git rev-parse --show-toplevel)"

dry_run=false
release_args=()
update_args=()
for arg in "$@"; do
    case "$arg" in
        --dry-run)
            dry_run=true
            release_args+=(--dry-run)
            update_args+=(--dry-run)
            ;;
        --yes|-y)
            release_args+=(--yes)
            ;;
        -h|--help)
            cat <<'EOF'
Usage: tools/update-and-release.sh [--dry-run] [--yes]

  Update dependencies (tools/update-packages.sh), then release develop
  (tools/release.sh). Run from develop (or main, which switches to develop)
  with a clean working tree.

Options:
  --dry-run   Passed to both scripts: show what would change without
              committing, pushing, deploying, or tagging.
  --yes, -y   Passed to release.sh: skip interactive confirmations.
EOF
            exit 0
            ;;
        *)
            echo "Unknown option: $arg" >&2
            exit 1
            ;;
    esac
done

# Switch from main to develop up front and re-exec develop's copy of this
# script (see the same block in release.sh for why). The checkout needs a
# clean tree; release.sh --check below verifies everything else.
if [[ "$(git symbolic-ref --short HEAD)" == "main" ]]; then
    if [[ -n "$(git status --porcelain --untracked-files=no)" ]]; then
        echo "Error: working tree is not clean" >&2
        exit 1
    fi
    echo "On main; switching to develop..."
    git checkout --quiet develop
    UPDATE_AND_RELEASE_START_BRANCH=main exec ./tools/update-and-release.sh "$@"
fi
start_branch=${UPDATE_AND_RELEASE_START_BRANCH:-$(git symbolic-ref --short HEAD)}

for helper in tools/release.sh tools/update-packages.sh; do
    if [[ ! -x "$helper" ]]; then
        echo "Error: required helper not found or not executable: $helper" >&2
        exit 1
    fi
done

./tools/release.sh --check
./tools/update-packages.sh "${update_args[@]+"${update_args[@]}"}"
./tools/release.sh "${release_args[@]+"${release_args[@]}"}"

# A real release ends on main. If nothing was released (or --dry-run), go
# back to main when we started there.
if [[ "$start_branch" == "main" ]] \
    && [[ "$(git symbolic-ref --short HEAD)" == "develop" ]]; then
    git checkout --quiet main
fi

if $dry_run; then
    echo
    echo "Note: in --dry-run, update-packages.sh commits nothing, so release.sh"
    echo "only sees commits that were already on develop."
fi
