#!/bin/sh
# usage: shot.sh DECK.html OUTDIR [N...]
# Screenshots slides at 1600×900 into OUTDIR/sN.png (every slide when no N is given), then a contact sheet if
# ImageMagick's montage is installed. QUERY (e.g. "?demo=fail") is added to the URL; BUDGET is the virtual time in ms
# (default 3000; give a demo enough to finish). Set CHROME to a Chrome or chrome-headless-shell binary to skip the search.
set -e
deck=$(cd "$(dirname "$1")" && pwd)/$(basename "$1"); out=$2; shift 2 || { echo "usage: shot.sh DECK.html OUTDIR [N...]" >&2; exit 2; }
mkdir -p "$out"
if [ -z "$CHROME" ]; then
  CHROME=$(find "$HOME/Library/Caches/ms-playwright" "$HOME/.cache/ms-playwright" -name chrome-headless-shell -type f 2>/dev/null | head -1)
  [ -n "$CHROME" ] || for c in "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" "$(command -v chromium || true)" "$(command -v google-chrome || true)"; do [ -x "$c" ] && CHROME=$c && break; done
fi
[ -x "$CHROME" ] || { echo "no Chrome found; set CHROME" >&2; exit 1; }
[ "$#" -gt 0 ] || set -- $(seq 1 "$(grep -c '<section class="slide' "$deck")")
for n in "$@"; do
  timeout 90 "$CHROME" --headless --no-sandbox --disable-gpu --hide-scrollbars --window-size=1600,900 --virtual-time-budget="${BUDGET:-3000}" \
    --screenshot="$out/s$n.png" "file://$deck${QUERY:-}#$n" >/dev/null 2>&1 || true
done
if command -v montage >/dev/null; then
  files=$(for n in "$@"; do printf '%s ' "$out/s$n.png"; done)
  montage $files -tile 3x -geometry 800x450+4+4 "$out/sheet.png" && echo "$out/sheet.png"
fi
ls "$out"
