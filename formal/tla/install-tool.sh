#!/usr/bin/env bash
set -euo pipefail

destination=${1:?Provide the destination for tla2tools.jar}
curl --fail --location --retry 5 --retry-all-errors --retry-delay 2 --output "$destination" \
    https://github.com/tlaplus/tlaplus/releases/download/v1.7.4/tla2tools.jar
expected=936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88
actual=$(sha256sum < "$destination" 2>/dev/null || shasum -a 256 < "$destination")
if [ "${actual%% *}" != "$expected" ]; then
    echo "tla2tools.jar checksum mismatch: ${actual%% *}" >&2
    exit 1
fi
