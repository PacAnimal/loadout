#!/usr/bin/env bash
# Parity on the Mac: insider's TUI in kitty with the reference config (testing/kitty/reference, unchanged; only
# testing/kitty/mac-overlay.conf's non-drawing lines on top) against `insider --gui`, both on `--demo=still`,
# on this Mac's display at its scale. Each window is captured on its own (`screencapture -l`: straight RGBA,
# title bar included), so what is behind it does not matter: the content is composited over a fixed backdrop
# and compared with examples/parity.rs as on Linux, and the two title bars must be the same system one.
# Needs an unlocked console (macOS shows no window contents to a locked one). Artifacts in $OUT.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
OUT="${OUT:-$ROOT/test-output/$(date -u +%Y%m%dT%H%M%SZ)-mac/parity}"
KITTY="${KITTY:-/Applications/kitty.app/Contents/MacOS/kitty}"
PAGES="${PARITY_PAGES:-summary performance processes settings}"
BIN="$ROOT/target/release/insider"
PARITY="$ROOT/target/release/examples/parity"
# as testing/linux/parity.sh: the theme's base (the TUI's OSC 11) at retro.conf's 0.85, the default foreground
BACKDROP=00ff00 BG=1c0803 ALPHA=0.85 FG=e89b64 PAD=2
SRGB="/System/Library/ColorSync/Profiles/sRGB Profile.icc"
mkdir -p "$OUT"
WORK="$(mktemp -d)"
SOCK="$WORK/kitty.sock"
PIDS=()
RESULTS=()

cleanup() {
	local p
	for p in "${PIDS[@]}"; do kill "$p" 2>/dev/null || true; done
	rm -rf "$WORK"
}
trap cleanup EXIT
fail() {
	echo "mac parity: FAILED — $*" >&2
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

[ -x "$KITTY" ] || fail "no kitty at $KITTY (KITTY=…)"
root="$(/usr/sbin/ioreg -n Root -d1)"
if grep -qE '"CGSSessionScreenIsLocked" ?= ?Yes|"IOConsoleLocked" ?= ?Yes' <<<"$root"; then
	fail "the screen is locked: macOS shows no window contents to a locked console"
fi
(cd "$ROOT" && cargo build --quiet --release -p insider --bin insider --example parity)
swiftc -O "$ROOT/testing/mac/windows.swift" -o "$WORK/windows" 2>"$WORK/swiftc.err" || fail "swiftc: $(cat "$WORK/swiftc.err")"

# window_of PID — WID of PID's window, once it is on screen
window_of() { WID="$("$WORK/windows" "$1" | awk 'NR == 1 { print $1 }')" && [ -n "$WID" ]; }
# capture NAME — the window WID into NAME.png; succeeds once two captures in a row are the same
LAST_SUM=''
capture_once() {
	screencapture -x -o -l "$WID" "$WORK/$1.png" 2>/dev/null || return 1
	local sum
	sum="$(md5 -q "$WORK/$1.png")"
	[ "$sum" = "$LAST_SUM" ] && return 0
	LAST_SUM="$sum"
	false
}
capture() {
	LAST_SUM=''
	wait_for "$1: two window captures in a row are the same" 30 capture_once "$1"
	# captures come in the display's colour space (Display P3 on a Retina panel): sRGB, as both draw
	sips -m "$SRGB" "$WORK/$1.png" --out "$OUT/$1.png" >/dev/null || fail "$1: sips could not convert to sRGB"
	# the title bar's height, the content rows its separator covers, its colour; the content over the backdrop
	read -r "${2}_TOP" "${2}_SEP" "${2}_BAR" < <("$PARITY" window "$OUT/$1.png" "$OUT/$1-content.png" "$BACKDROP") ||
		fail "$1: not a translucent window under a title bar"
}

K() { "$KITTY" @ --to "unix:$SOCK" "$@"; }
kitty_start() {
	"$WORK/windows" park
	rm -f "$SOCK"
	"$KITTY" --single-instance=no --config "$ROOT/testing/kitty/reference/kitty.conf" \
		--config "$ROOT/testing/kitty/mac-overlay.conf" --listen-on "unix:$SOCK" "$@" >"$WORK/kitty.log" 2>&1 &
	KITTY_PID=$!
	PIDS+=("$KITTY_PID")
	wait_for "kitty remote control answers" 30 K ls
	wait_for "kitty (pid $KITTY_PID) has a window on screen" 15 window_of "$KITTY_PID"
}
kitty_stop() { kill "$KITTY_PID" 2>/dev/null || true; wait "$KITTY_PID" 2>/dev/null || true; }

# --- calibration: █ in the first and the last cell, in the default foreground -----------------------------
kitty_start sh -c 'printf "\033[?25l\033[2J\033[H█\033[999;999H█"; exec sleep 600'
ls_json="$(K ls)"
COLS="$(jq -r '.[0].tabs[0].windows[0].columns' <<<"$ls_json")"
ROWS="$(jq -r '.[0].tabs[0].windows[0].lines' <<<"$ls_json")"
calibrated() { [[ "$(K get-text)" == *'█'* ]]; }
wait_for "calibration cells drawn" 15 calibrated
capture calibrate CAL
read -r OX OY CW CH < <("$PARITY" calibrate "$OUT/calibrate-content.png" "$COLS" "$ROWS" "$FG") ||
	fail "could not measure kitty's grid from $OUT/calibrate-content.png"
echo "   kitty: ${COLS}x${ROWS} cells of ${CW}x${CH} px, origin ${OX},${OY}; title bar ${CAL_TOP} px #${CAL_BAR}"
kitty_stop

rc=0
for page in $PAGES; do
	echo "── $page ──"
	title="$(tr '[:lower:]' '[:upper:]' <<<"[ $page ]")"
	kitty_start "$BIN" --demo=still --page "$page"
	tui_page() { [[ "$(K get-text)" == *"$title"* ]]; }
	wait_for "kitty: insider shows $title" 30 tui_page
	capture "$page-kitty" KIT
	K get-text >"$OUT/$page-kitty.txt"
	kitty_stop

	dump="$WORK/gui.dump" shot="$WORK/shot.png"
	rm -f "$dump" "$shot" "$shot.req"
	"$WORK/windows" park
	INSIDER_GUI_DUMP="$dump" INSIDER_GUI_SHOT="$shot" "$BIN" --gui --demo=still --page "$page" >"$WORK/gui.log" 2>&1 &
	GUI_PID=$!
	PIDS+=("$GUI_PID")
	header() { sed -n "s/^$1: //p" "$dump" 2>/dev/null | head -n 1; }
	gui_rows() { awk 'h && /^[a-z]+: / { next } { h = 0; print }' h=1 "$dump"; }
	gui_page() { [ -s "$dump" ] && [[ "$(gui_rows)" == *"$title"* ]]; }
	wait_for "gui: insider shows $title" 30 gui_page
	wait_for "gui (pid $GUI_PID) has a window on screen" 15 window_of "$GUI_PID"
	capture "$page-gui" GUI
	gui_rows >"$OUT/$page-gui.txt"
	touch "$shot.req"
	served() { [ -s "$shot" ] && [ ! -e "$shot.req" ]; }
	wait_for "gui: INSIDER_GUI_SHOT served" 15 served
	cp "$shot" "$OUT/$page-shot.png"
	[[ "$(header size)" =~ ^([0-9]+)x([0-9]+)\ [0-9]+x[0-9]+\ scale\ ([0-9.]+)$ ]] || fail "gui: no size line"
	grid="${BASH_REMATCH[1]},${BASH_REMATCH[2]}" scale="${BASH_REMATCH[3]%.*}"
	images="$(header images)"
	kill "$GUI_PID" 2>/dev/null || true
	wait "$GUI_PID" 2>/dev/null || true

	ok=1
	# the same system title bar: as tall, and the same colour (away from the title text)
	bar_diff=0
	for i in 0 2 4; do
		d=$((16#${KIT_BAR:i:2} - 16#${GUI_BAR:i:2}))
		d=${d#-}
		[ "$d" -le "$bar_diff" ] || bar_diff=$d
	done
	if [ "$KIT_TOP" != "$GUI_TOP" ] || [ "$KIT_SEP" != "$GUI_SEP" ] || [ "$bar_diff" -gt 6 ]; then
		echo "FAIL title bar: kitty ${KIT_TOP} px #${KIT_BAR}, gui ${GUI_TOP} px #${GUI_BAR}"
		ok=0
	else
		echo "ok   title bar: ${GUI_TOP} px #${GUI_BAR} in both"
	fi
	args=(--kitty "$OUT/$page-kitty-content.png" --kitty-text "$OUT/$page-kitty.txt"
		--cols "$COLS" --rows "$ROWS" --origin "$OX,$OY" --cell "$CW,$CH" --pad "$PAD" --scale "${scale:-1}"
		--backdrop "$BACKDROP" --alpha "$ALPHA" --bg "$BG" --chrome-top "$KIT_SEP" --out "$OUT" --name "$page")
	if [ "$page" = summary ]; then
		"$PARITY" self-check "${args[@]}" || { echo "FAIL self-check: the thresholds do not catch a regression"; ok=0; }
	fi
	"$PARITY" compare "${args[@]}" --gui "$OUT/$page-gui-content.png" --gui-text "$OUT/$page-gui.txt" \
		--shot "$OUT/$page-shot.png" --gui-grid "$grid" --images "$images" || ok=0
	if [ "$ok" = 1 ]; then RESULTS+=("$page: passed"); else RESULTS+=("$page: FAILED"); rc=1; fi
done

echo "── mac parity ──"
printf '   %s\n' "${RESULTS[@]}"
[ "$rc" = 0 ] || fail "artifacts in $OUT"
echo "mac parity: passed (artifacts in $OUT)"
