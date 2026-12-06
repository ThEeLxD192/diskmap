#!/usr/bin/env bash
# Raises diskmap's version in Cargo.toml and Cargo.lock.
# Usage: scripts/bump-version.sh patch|minor|major
# In GitHub Actions it also writes new_version and tag_name to $GITHUB_OUTPUT.
set -euo pipefail
cd "$(dirname "$0")/.."

bump_type=${1:-patch}
cargo_file=Cargo.toml
lock_file=Cargo.lock

# The [package] version: exactly one, three-part SemVer.
current=$(awk '
    /^\[/ { section = ($0 == "[package]") }
    section && /^version = "[^"]+"$/ { split($0, p, "\""); v = p[2]; n++ }
    END { if (n != 1) exit 1; print v }
' "$cargo_file") || { echo "Error: Cargo.toml must declare one [package] version." >&2; exit 1; }
if [[ ! $current =~ ^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$ ]]; then
    echo "Error: the version must be a three-part SemVer, not $current." >&2
    exit 1
fi
# Cargo.lock must agree before anything changes.
locked=$(awk '
    /^\[\[package\]\]$/ { pkg = "" }
    /^name = "/ { split($0, p, "\""); pkg = p[2] }
    /^version = "/ && pkg == "diskmap" { split($0, p, "\""); print p[2] }
' "$lock_file")
if [[ $locked != "$current" ]]; then
    echo "Error: Cargo.lock has diskmap ${locked:-missing}, Cargo.toml $current." >&2
    exit 1
fi

IFS=. read -r major minor patch <<< "$current"
case "$bump_type" in
    patch) patch=$((patch + 1)) ;;
    minor) minor=$((minor + 1)); patch=0 ;;
    major) major=$((major + 1)); minor=0; patch=0 ;;
    *) echo "Unknown bump type: $bump_type. Use patch, minor or major." >&2; exit 1 ;;
esac
new="$major.$minor.$patch"

tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
awk -v v="$new" '
    /^\[/ { section = ($0 == "[package]") }
    section && /^version = "[^"]+"$/ { sub(/"[^"]+"/, "\"" v "\"") }
    { print }
' "$cargo_file" > "$tmp/cargo"
awk -v v="$new" '
    /^\[\[package\]\]$/ { pkg = "" }
    /^name = "/ { split($0, p, "\""); pkg = p[2] }
    /^version = "/ && pkg == "diskmap" { sub(/"[^"]+"/, "\"" v "\"") }
    { print }
' "$lock_file" > "$tmp/lock"
# Written in place: keeps the files' permissions.
cat "$tmp/cargo" > "$cargo_file"
cat "$tmp/lock" > "$lock_file"

echo "Bumping version: $current -> $new ($bump_type)"
if [[ -n ${GITHUB_OUTPUT:-} ]]; then
    printf 'new_version=%s\ntag_name=v%s\n' "$new" "$new" >> "$GITHUB_OUTPUT"
fi
