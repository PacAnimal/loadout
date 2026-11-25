#!/usr/bin/env bash
# windowBlur on the Mac: `loadout --gui --demo=still --transparency 50` over the `pattern` example's bands,
# once with --blur 0 and once with --blur 5, each copied off the screen where its window is (`screencapture -R`:
# what the display shows there, the window composited over what is behind it). examples/blurcheck.rs judges the
# two copies, each against loadout's own frame of its run: the checker sharp without blur, blurred with it, and the bands still
# showing through (not opaque). Needs an unlocked console, as testing/mac/parity.sh. Artifacts in $OUT.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
OUT="${OUT:-$ROOT/test-output/$(date -u +%Y%m%dT%H%M%SZ)-mac/blur}"
BIN="$ROOT/target/release/loadout"
EX="$ROOT/target/release/examples"
mkdir -p "$OUT"
WORK="$(mktemp -d)"
PIDS=()

cleanup() {
	local p
	for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null || true; done
	rm -rf "$WORK"
}
trap cleanup EXIT
fail() {
	echo "mac blur: FAILED — $*" >&2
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

root="$(/usr/sbin/ioreg -n Root -d1)"
if grep -qE '"CGSSessionScreenIsLocked" ?= ?Yes|"IOConsoleLocked" ?= ?Yes' <<<"$root"; then
	fail "the screen is locked: macOS shows no window contents to a locked console"
fi
if [ "$(defaults read com.apple.universalaccess reduceTransparency 2>/dev/null)" = 1 ]; then
	fail "Accessibility > Display > Reduce transparency is on: macOS draws no blur (turn it off to run this)"
fi
(cd "$ROOT" && cargo build --quiet --release -p loadout --bin loadout --example pattern --example blurcheck)
swiftc -O "$ROOT/testing/mac/windows.swift" -o "$WORK/windows" 2>"$WORK/swiftc.err" || fail "swiftc: $(cat "$WORK/swiftc.err")"
"$EX/blurcheck" self-check >"$OUT/self-check.txt" || fail "blurcheck self-check: $(cat "$OUT/self-check.txt")"

# bounds PID — WX WY WW WH: PID's window in points
bounds() { read -r _ WX WY WW WH _ < <("$WORK/windows" "$1" | head -n 1) && [ -n "${WH:-}" ]; }

"$WORK/windows" park
"$EX/pattern" >"$WORK/pattern.log" 2>&1 &
PATTERN_PID=$!
PIDS+=("$PATTERN_PID")
wait_for "the pattern window is on screen" 15 bounds "$PATTERN_PID"

# run BLUR — loadout at --blur BLUR over the pattern: $OUT/blur-BLUR.png (the screen), -shot.png (its frame)
run() {
	local blur="$1" dump="$WORK/dump-$1" shot="$WORK/shot-$1.png" pid
	rm -f "$dump" "$shot" "$shot.req"
	"$WORK/windows" park
	LOADOUT_GUI_DUMP="$dump" LOADOUT_GUI_SHOT="$shot" "$BIN" --gui --demo=still --transparency 50 --blur "$blur" \
		>"$WORK/gui-$blur.log" 2>&1 &
	pid=$!
	PIDS+=("$pid")
	header() { sed -n "s/^$1: //p" "$dump" 2>/dev/null | head -n 1; }
	blur_is() { [ "$(header blur)" = "available, level $blur, shown $blur" ]; }
	wait_for "blur $blur: the dump says 'blur: available, level $blur, shown $blur'" 30 blur_is
	wait_for "blur $blur: loadout's window is on screen" 15 bounds "$pid"
	touch "$shot.req"
	served() { [ -s "$shot" ] && [ ! -e "$shot.req" ]; }
	wait_for "blur $blur: LOADOUT_GUI_SHOT served" 15 served
	cp "$shot" "$OUT/blur-$blur-shot.png"
	# the window as the display shows it, at its pixel size; two copies in a row alike, so it has settled
	local last='' sum
	settled() {
		screencapture -x -R "$WX,$WY,$WW,$WH" "$OUT/blur-$blur.png" 2>/dev/null || return 1
		sum="$(md5 -q "$OUT/blur-$blur.png")"
		[ "$sum" = "$last" ] && return 0
		last="$sum"
		false
	}
	wait_for "blur $blur: two screen copies in a row are the same" 30 settled
	[[ "$(header size)" =~ ^[0-9]+x[0-9]+\ ([0-9]+)x([0-9]+)\ scale ]] || fail "blur $blur: no size line"
	local fw="${BASH_REMATCH[1]}" fh="${BASH_REMATCH[2]}" ch
	# the copy holds the title bar above the frame: keep the frame's rows only, so copies and frame line up
	ch="$(sips -g pixelHeight "$OUT/blur-$blur.png" | awk '/pixelHeight/ { print $2 }')"
	[ "$ch" -ge "$fh" ] || fail "blur $blur: the screen copy ($ch px) is shorter than loadout's frame ($fh px)"
	sips -c "$fh" "$fw" --cropOffset "$((ch - fh))" 0 "$OUT/blur-$blur.png" --out "$OUT/blur-$blur-frame.png" >/dev/null ||
		fail "blur $blur: sips could not crop the copy to the frame"
	kill "$pid" 2>/dev/null || true
	wait "$pid" 2>/dev/null || true
}
run 0
run 5

"$EX/blurcheck" compare "$OUT/blur-0-frame.png" "$OUT/blur-0-shot.png" "$OUT/blur-5-frame.png" "$OUT/blur-5-shot.png" |
	tee "$OUT/verdict.txt" || fail "blurcheck: $(cat "$OUT/verdict.txt" 2>/dev/null)"
echo "mac blur: passed (artifacts in $OUT)"
