#!/usr/bin/env bash
set -euo pipefail

jar=$1
module=$2
config=$3
shift 3
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
for invariant; do
    {
        tr -d '\r' < "$config.cfg" | awk '!/^[[:space:]]*PROPERTY([[:space:]]|$)/'
        printf '\nINVARIANT %s\n' "$invariant"
    } > "$work/witness.cfg"
    status=0
    java -XX:+UseParallelGC -jar "$jar" -workers 1 \
        -metadir "$work/states-$invariant" -config "$work/witness.cfg" "$module.tla" \
        > "$work/raw.log" 2>&1 || status=$?
    tr -d '\r' < "$work/raw.log" > "$work/log"
    cat "$work/log"
    test "$status" -eq 12
    grep -F "Invariant $invariant is violated." "$work/log"
done
