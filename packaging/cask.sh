#!/bin/sh
# Print the Homebrew cask for a macOS release archive, its sha256 filled in.
# Usage: packaging/cask.sh .build/kajo-VERSION-macos-arm64.tar.gz
set -eu
archive=$1
sum=$(shasum -a 256 "$archive" | cut -d' ' -f1)
sed "s/sha256 \"SHA256\"/sha256 \"$sum\"/" "$(dirname "$0")/homebrew/kajo.rb"
