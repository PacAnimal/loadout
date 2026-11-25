#!/usr/bin/env bash
# The Settings page's step arrows on the Mac: `loadout --gui --demo=still --page settings`, real clicks on the
# ‹ and the › of the Window transparency row (windows.swift posts them), and the dump (LOADOUT_GUI_DUMP) must
# show the value one step down, then back up. --demo saves nothing. Needs an unlocked console.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
BIN="$ROOT/target/release/loadout"
WORK="$(mktemp -d)"
GUI_PID=''

cleanup() {
	[ -z "$GUI_PID" ] || kill "$GUI_PID" 2>/dev/null || true
	rm -rf "$WORK"
}
trap cleanup EXIT
fail() {
	echo "mac settings: FAILED — $*" >&2
	exit 1
}
wait_for() {
	local what="$1" timeout="$2" deadline
	shift 2
	deadline=$((SECONDS + timeout))
	until "$@" >/dev/null 2>&1; do
		[ "$SECONDS" -lt "$deadline" ] || fail "timed out after ${timeout}s waiting for: $what"
		sleep 0.2
	done
	echo "ok: $what"
}

(cd "$ROOT" && cargo build --quiet --release -p loadout --bin loadout)
swiftc -O "$ROOT/testing/mac/windows.swift" -o "$WORK/windows" 2>"$WORK/swiftc.err" || fail "swiftc: $(cat "$WORK/swiftc.err")"

DUMP="$WORK/dump"
"$WORK/windows" park
LOADOUT_GUI_DUMP="$DUMP" "$BIN" --gui --demo=still --page settings >"$WORK/gui.log" 2>&1 &
GUI_PID=$!
header() { sed -n "s/^$1: //p" "$DUMP" 2>/dev/null | head -n 1; }
rows() { awk 'h && /^[a-z]+: / { next } { h = 0; print }' h=1 "$DUMP"; }
row_text() { rows | grep -F 'Window transparency'; }
shows() { [[ "$(row_text)" == *"‹ $1 ›"* ]]; }
bounds() { read -r _ WX WY WW WH _ < <("$WORK/windows" "$GUI_PID" | head -n 1) && [ -n "${WH:-}" ]; }
wait_for "the Settings page shows 'Window transparency (GUI) ‹ 15 % ›'" 30 shows '15 %'
wait_for "loadout's window is on screen" 15 bounds

[[ "$(header size)" =~ ^[0-9]+x[0-9]+\ ([0-9]+)x([0-9]+)\ scale\ ([0-9.]+)$ ]] || fail "no size line"
fh="${BASH_REMATCH[2]}" scale="${BASH_REMATCH[3]}"
[[ "$(header cell)" =~ ^([0-9]+)x([0-9]+)\ at\ ([0-9]+),([0-9]+)$ ]] || fail "no cell line"
cw="${BASH_REMATCH[1]}" ch="${BASH_REMATCH[2]}" cx="${BASH_REMATCH[3]}" cy="${BASH_REMATCH[4]}"
# click GLYPH — the middle of the cell holding GLYPH on the row, in screen points: the content sits under the
# title bar, at the bottom of the window's bounds
click() {
	local row col
	row="$(rows | grep -nF 'Window transparency' | cut -d: -f1)"
	col="$(row_text | GLYPH="$1" python3 -c 'import os, sys; print(sys.stdin.read().index(os.environ["GLYPH"]))')"
	read -r x y < <(python3 -c "s = $scale; top = $WY + $WH - $fh / s
print($WX + ($cx + $col * $cw + $cw / 2) / s, top + ($cy + ($row - 1) * $ch + $ch / 2) / s)")
	"$WORK/windows" click "$x" "$y"
}
click '‹'
wait_for "a click on ‹ steps the transparency down to 10 %" 10 shows '10 %'
click '›'
wait_for "a click on › steps it back up to 15 %" 10 shows '15 %'
click '›'
wait_for "another click on › steps it up to 20 %" 10 shows '20 %'
echo "mac settings: passed"
