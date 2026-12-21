#!/bin/bash
# Copy the checked-in seeds into the corpus directories libFuzzer reads.
#
#   fuzz/seed-corpus.sh
#
# fuzz_fixture's seeds pick one committed fixture each, unpatched: plain,
# zstd, zlib and LZO files, DUP metadata, a sparse file, a symlink chain,
# trees spanning several leaves and subvolumes. The fuzzer grows patches from
# there.
set -eu
cd "$(dirname "$0")"
for dir in seeds/*/; do
    target=$(basename "$dir")
    mkdir -p "corpus/$target"
    cp -n "$dir"* "corpus/$target/"
done
