#!/usr/bin/env bash
# Fails, naming them, unless every environment variable named is set and not empty. The
# release workflow passes the repository secrets it needs through the step's environment.
#
#   require-secrets.sh NAME...
set -euo pipefail
missing=()
for secret in "$@"; do
    [[ -n ${!secret:-} ]] || missing+=("$secret")
done
if (( ${#missing[@]} )); then
    echo "::error::A release needs these repository secrets, which are missing or empty: ${missing[*]}. See docs/ci.md."
    exit 1
fi
