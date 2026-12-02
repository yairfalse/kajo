#!/bin/sh
# Write the source archive the distribution builds use: the committed tree
# at HEAD, its crates vendored, and a cargo configuration that reads them, so
# `make build` needs no network. Usage: packaging/source.sh VERSION OUTPUT
set -eu
version=$1
output=$2
case "$output" in /*) ;; *) echo "OUTPUT must be an absolute path" >&2; exit 2 ;; esac
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
tree="$stage/kajo-$version"
git archive --format=tar --prefix="kajo-$version/" HEAD | tar -x -C "$stage"
(cd "$tree" && cargo vendor --locked --versioned-dirs vendor > /dev/null)
mkdir -p "$tree/.cargo"
cat > "$tree/.cargo/config.toml" <<'CONFIG'
[source.crates-io]
replace-with = "vendored-sources"

[source.vendored-sources]
directory = "vendor"

[net]
offline = true
CONFIG
# No macOS extended attributes: Linux tar warns on each one.
COPYFILE_DISABLE=1 tar --no-xattrs -czf "$output" -C "$stage" "kajo-$version"
echo "$output"
