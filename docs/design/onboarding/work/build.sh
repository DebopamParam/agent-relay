#!/bin/sh
# usage: build.sh OUT.html PART.html...
# Concatenates head.html, the slide parts in the order given, and tail.html into one self-contained deck.
set -e
here=$(cd "$(dirname "$0")" && pwd)
out=$1; shift
[ -n "$out" ] && [ "$#" -gt 0 ] || { echo "usage: build.sh OUT.html PART.html..." >&2; exit 2; }
cat "$here/head.html" "$@" "$here/tail.html" > "$out"
echo "$out: $(grep -c '<section class="slide' "$out") slides"
