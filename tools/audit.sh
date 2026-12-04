#!/bin/bash
set -euo pipefail

# Check dependencies for known vulnerabilities:
#   cloudflare/  npm audit
#   pulumi/      npm audit
#   lambda/      cargo audit (RustSec; ignores listed in lambda/.cargo/audit.toml)
#
# Report-only by default: findings are printed with a summary, but the exit
# status is 0 so a release is never blocked by an advisory that upstream has
# not fixed yet. Pass --strict to exit 1 when any audit reports findings or
# could not run (e.g. network error).
#
# Usage: tools/audit.sh [--strict]

cd "$(git rev-parse --show-toplevel)"

strict=false
for arg in "$@"; do
    case "$arg" in
        --strict) strict=true ;;
        -h|--help)
            cat <<'EOF'
Usage: tools/audit.sh [--strict]

  Run npm audit (cloudflare/, pulumi/) and cargo audit (lambda/), then
  print a summary. Exits 0 even when findings are reported.

Options:
  --strict  Exit 1 if any audit reports findings or fails to run.
EOF
            exit 0
            ;;
        *)
            echo "Unknown option: $arg" >&2
            exit 1
            ;;
    esac
done

summary=()
problems=0

# run_audit <label> <dir> <command...>
run_audit() {
    local label=$1 dir=$2
    shift 2
    echo
    echo "==> $label"
    if ( cd "$dir" && "$@" ); then
        summary+=("  ok        $label")
    else
        summary+=("  WARNING   $label (findings reported or audit failed; see above)")
        problems=$((problems + 1))
    fi
}

run_audit "cloudflare: npm audit" cloudflare npm audit
run_audit "pulumi: npm audit" pulumi npm audit

if command -v cargo-audit >/dev/null 2>&1; then
    run_audit "lambda: cargo audit" lambda cargo audit
else
    echo
    echo "==> lambda: cargo audit"
    echo "cargo-audit is not installed; run: cargo install cargo-audit --locked"
    summary+=("  SKIPPED   lambda: cargo audit (cargo-audit not installed)")
    problems=$((problems + 1))
fi

echo
echo "==> Audit summary"
printf '%s\n' "${summary[@]}"

if [[ "$problems" -gt 0 ]]; then
    echo "$problems audit(s) need attention."
    if $strict; then
        exit 1
    fi
fi
exit 0
