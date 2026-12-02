#!/bin/sh
# Print the Homebrew cask for a macOS release archive, its sha256 filled in.
# Usage: packaging/cask.sh .build/kajo-VERSION-macos-arm64.tar.gz
set -eu
archive=$1
[ -f "$archive" ] || { echo "No archive at $archive" >&2; exit 1; }
# Only the archive the cask downloads: kajo-VERSION-macos-arm64.tar.gz.
version=$(sed -n 's/^  version "\(.*\)"/\1/p' "$(dirname "$0")/homebrew/kajo.rb")
expected="kajo-$version-macos-arm64.tar.gz"
[ "$(basename "$archive")" = "$expected" ] || { echo "The cask downloads $expected, not $(basename "$archive")." >&2; exit 1; }
line=$(shasum -a 256 "$archive")
sum=${line%% *}
case "$sum" in
  *[!0-9a-f]* | "") echo "Could not checksum $archive" >&2; exit 1 ;;
esac
[ ${#sum} -eq 64 ] || { echo "Could not checksum $archive" >&2; exit 1; }
sed "s/sha256 \"SHA256\"/sha256 \"$sum\"/" "$(dirname "$0")/homebrew/kajo.rb"
