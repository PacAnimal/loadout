#!/usr/bin/env bash
# Pixel parity: insider's TUI in kitty with the user's Mac kitty config against `insider --gui`, both on the
# held demo machine (`--demo=still`), on sway (it composites, so window transparency is real) over a solid
# #00ff00 backdrop, at output scale 1 and 2 (Retina-like):
#   testing/linux/parity.sh sway
# For each scale: a calibration kitty (█ in the first and last cell) measures kitty's grid (padding, cell
# size). Then for each page (summary, performance, processes, settings), first kitty runs `insider
# --demo=still --page <slug>` and the window is captured once its pixels stop changing, then
# `insider --gui --demo=still --page <slug>` gets the same window size and is captured the same way, with
# its INSIDER_GUI_SHOT. The parity compare tool (crates/insider/examples/parity.rs) checks text, geometry,
# every cell, transparency, the graph cells and the shot. On failure it writes <page>-diff.png,
# <page>-heatmap.png and <page>-cells.txt.
# kitty config: testing/kitty/reference/kitty.conf (which includes retro.conf), then testing/kitty/parity-overlay.conf.
#   INSIDER_BIN  binary (default /target/debug/insider)
#   PARITY_BIN   compare tool (default /target/debug/examples/parity; cargo build -p insider --example parity)
#   OUT          artifacts in $OUT/<desktop>/scale<n>/ (default /src/test-output/e2e)
#   PARITY_PAGES pages to check (default "summary performance processes settings")
# Every wait polls a real condition with a deadline: the window shows up in swaymsg, kitty answers remote control,
# the GUI dump's frame counter and size, or two captures in a row are the same. Nothing sleeps to synchronise.
set -euo pipefail
# shellcheck disable=SC2329 # predicates run through wait_for/check
# shellcheck source=testing/linux/lib.sh
. "$(dirname "$0")/lib.sh"

DESKTOP_ARG="${1:-sway}"
[ "$DESKTOP_ARG" = sway ] || { echo "usage: $0 sway (parity needs sway's compositing and IPC)" >&2; exit 2; }
# room at scale 2 for the GUI's own first size (1280x800 logical): a window wider than its output is clamped
# by sway and goes on asking for that size, so it never holds still at kitty's
# shellcheck disable=SC2034 # read by desktop_start in lib.sh
SCREEN_W=2800 SCREEN_H=1800
e2e_init sway "kitty/gui parity"
trap e2e_cleanup EXIT

ROOT="$(cd "$LIB_DIR/../.." && pwd)"
PARITY="${PARITY_BIN:-/target/debug/examples/parity}"
PAGES="${PARITY_PAGES:-summary performance processes settings}"
BACKDROP=00ff00
# retro.conf: background_opacity 0.85, foreground #e89b64; kitty.conf: window_padding_width 2. The default
# background is not retro.conf's #120701: the TUI sets kitty's to its theme's base (#1c0803) with OSC 11, and
# the GUI paints the same. PARITY_BG overrides it
KITTY_BG="${PARITY_BG:-1c0803}" ALPHA=0.85 KITTY_FG=e89b64 PAD=2
SOCK="$WORK/kitty.sock"
DUMP="$WORK/gui.dump"
VIEW_PID=''
RESULTS=()

[ -x "$PARITY" ] || fail "no compare tool at $PARITY (cargo build -p insider --example parity, or PARITY_BIN)"

K() { as_user PATH="$PATH" kitty @ --to "unix:$SOCK" "$@"; }
screen() { if [ -n "${GUI_PID:-}" ]; then gui_rows; else K get-text 2>/dev/null; fi; }
on_fail() {
	screen >"$OUT_D/failure-screen.txt" 2>/dev/null || true
	for f in "$WORK"/*.err; do
		[ -s "$f" ] || continue
		echo "--- $(basename "$f") ---" >&2
		tail -n 20 "$f" >&2
	done
}

# --- fonts and config for the session user -------------------------------------------------------------
desktop_start
install_bin
fonts="$WORK/home/.local/share/fonts"
mkdir -p "$fonts" "$WORK/kitty"
cp "$ROOT"/crates/insider/assets/fonts/JetBrainsMono-{Regular,Bold}.ttf "$fonts/"
cp "$ROOT"/testing/kitty/reference/{kitty,retro}.conf "$ROOT"/testing/kitty/parity-overlay.conf "$WORK/kitty/"
chown -R "$SESSION_USER" "$WORK/home" "$WORK/kitty"
U fc-cache -f "$fonts" >/dev/null
jetbrains() { [[ "$(U fc-list : family)" == *'JetBrains Mono'* ]]; }
check "fontconfig of $SESSION_USER lists JetBrains Mono" jetbrains

# --- the backdrop and floating windows -------------------------------------------------------------------
# every window floats at the size it asks for; the GUI is then resized to kitty's
sway_cmd() { local r; r="$(S "$@" 2>&1)" || fail "swaymsg $*: $r"; }
# quoted: unquoted, sway would split at the comma and run the move at once
sway_cmd 'for_window [app_id=".*"] "floating enable, move position 40 40"'
sway_cmd -- output "$SWAY_OUTPUT" bg "#$BACKDROP" solid_color
root_px() { shot root && convert "$OUT_D/root.png" -format '%[hex:p{5,5}]' info: 2>/dev/null; }
backdrop_shown() { [ "$(root_px | tr 'A-F' 'a-f' | cut -c1-6)" = "$BACKDROP" ]; }
wait_for "sway shows the #$BACKDROP backdrop" 20 backdrop_shown

# --- capture helpers ---------------------------------------------------------------------------------------
# window rectangle in physical px of the X root: WX WY WW WH (sway reports logical px of its output)
window_px() {
	local v x y w h pid
	v="$(sway_view)" || return 1
	read -r x y w h _ _ pid _ <<<"$v"
	[ "$pid" = "$VIEW_PID" ] || return 1
	local X=0 Y=0
	eval "$(xdotool getwindowgeometry --shell "$NESTED_XWIN" | grep -E '^(X|Y)=')"
	WX=$((X + x * SCALE)) WY=$((Y + y * SCALE)) WW=$((w * SCALE)) WH=$((h * SCALE)) LW=$w LH=$h LX=$x LY=$y
	[ "$WW" -gt 0 ] && [ "$WH" -gt 0 ]
}
# capture NAME: the window's pixels into NAME.png; succeeds once they equal the previous capture
LAST_SUM=''
capture_once() {
	window_px || return 1
	# WANT_PX: a window still settling into its size is not captured
	[ -z "${WANT_PX:-}" ] || [ "${WW}x${WH}" = "$WANT_PX" ] || return 1
	import -window root "$WORK/cap.png" 2>/dev/null || return 1
	convert "$WORK/cap.png" -crop "${WW}x${WH}+${WX}+${WY}" +repage "$WORK/$1.png" || return 1
	# a window reaching past the output crops short
	[ "$(identify -format '%wx%h' "$WORK/$1.png")" = "${WW}x${WH}" ] || return 1
	local sum
	sum="$(convert "$WORK/$1.png" ppm:- | md5sum | cut -d' ' -f1)"
	if [ "$sum" = "$LAST_SUM" ]; then return 0; fi
	LAST_SUM="$sum"
	return 1
}
capture() {
	LAST_SUM=''
	wait_for "$1: two captures in a row of the ${WW:-?}x${WH:-?} window are the same" 30 capture_once "$1"
	cp "$WORK/$1.png" "$OUT_D/$1.png"
}

kitty_start() {
	rm -f "$SOCK"
	spawn "$WORK/kitty.log" "$WORK/kitty.err" kitty --config "$WORK/kitty/kitty.conf" \
		--config "$WORK/kitty/parity-overlay.conf" --listen-on "unix:$SOCK" "$@"
	KITTY_PID="$SPAWNED" VIEW_PID="$SPAWNED"
	wait_for "kitty remote control answers" 30 K ls
	wait_for "kitty (pid $KITTY_PID) is a window in sway" 15 window_px
}
kitty_stop() {
	stop_pids "$KITTY_PID"
	gone() { ! sway_view >/dev/null 2>&1; }
	wait_for "kitty's window is gone" 15 gone
}
kitty_grid() {
	local ls
	ls="$(K ls)" || return 1
	COLS="$(jq -r '.[0].tabs[0].windows[0].columns' <<<"$ls")"
	ROWS="$(jq -r '.[0].tabs[0].windows[0].lines' <<<"$ls")"
	[ "$COLS" -gt 0 ] && [ "$ROWS" -gt 0 ]
}

GUI_PID=''
gui_rows() { [ -s "$DUMP" ] && awk 'h && /^[a-z]+: / { next } { h = 0; print }' h=1 "$DUMP"; }
gui_header() { sed -n "s/^$1: //p" "$DUMP" 2>/dev/null | head -n 1; }
gui_frame_above() { local f; f="$(gui_header frame)" && [ "${f:-0}" -gt "$1" ]; }
gui_size_is() {
	local s
	s="$(gui_header size)"
	[[ $s =~ ^([0-9]+)x([0-9]+)\ ([0-9]+)x([0-9]+)\ scale ]] || return 1
	GUI_GRID="${BASH_REMATCH[1]},${BASH_REMATCH[2]}"
	[ "${BASH_REMATCH[3]}x${BASH_REMATCH[4]}" = "$1" ]
}

# --- one output scale ----------------------------------------------------------------------------------
run_scale() {
	SCALE="$1"
	local top="$OUT_D" rc=0
	OUT_D="$top/scale$SCALE"
	mkdir -p "$OUT_D"
	S -- output "$SWAY_OUTPUT" scale "$SCALE" >/dev/null || fail "swaymsg output scale $SCALE"
	# as numbers: sway reports 1.0
	scale_is() {
		[ "$(S -t get_outputs -r | jq -r --arg o "$SWAY_OUTPUT" --argjson s "$1" '.[] | select(.name == $o) | .scale == $s')" = true ]
	}
	wait_for "sway output $SWAY_OUTPUT has scale $SCALE" 15 scale_is "$SCALE"
	echo "── scale $SCALE ──"

	# calibration: █ in the first and the last cell, in the default foreground, cursor hidden
	kitty_start sh -c 'printf "\033[?25l\033[2J\033[H█\033[999;999H█"; exec sleep infinity'
	check "kitty grid known (kitty @ ls)" kitty_grid
	calibrated() { [[ "$(K get-text)" == *'█'* ]]; }
	wait_for "calibration cells drawn" 15 calibrated
	capture calibrate
	local grid
	grid="$("$PARITY" calibrate "$OUT_D/calibrate.png" "$COLS" "$ROWS" "$KITTY_FG")" ||
		fail "could not measure kitty's grid from $OUT_D/calibrate.png"
	read -r OX OY CW CH <<<"$grid"
	local kw=$LW kh=$LH
	echo "   kitty: ${COLS}x${ROWS} cells of ${CW}x${CH} px, origin ${OX},${OY}, window ${WW}x${WH} px (${kw}x${kh} logical)"
	kitty_stop
	# every capture is of a window at the calibrated size. On Wayland both kitty and winit learn the output's
	# scale after their first configure and may ask for their own size again afterwards: the window is asked
	# back to this size until sway reports it
	local want="$((kw * SCALE))x$((kh * SCALE))"
	# and back in the top left corner: a window that grew and was resized may sit partly off the output
	at_size() {
		window_px && [ "${WW}x${WH}" = "$want" ] && [ "$LX" -lt 50 ] && [ "$LY" -lt 50 ] && return 0
		S "[pid=$VIEW_PID] floating enable, resize set width $kw px height $kh px, move position 40 40" >/dev/null
		false
	}

	local page
	for page in $PAGES; do
		echo "── scale $SCALE: $page ──"
		# kitty
		kitty_start sh -c "'$BIN' --demo=still --page $page 2>'$WORK/insider-tui.err'; exec sleep infinity"
		local title
		title="$(tr '[:lower:]' '[:upper:]' <<<"[ $page ]")"
		tui_page() { [[ "$(K get-text)" == *"$title"* ]]; }
		wait_for "kitty: insider shows $title" 30 tui_page
		wait_for "kitty: its window is $want px" 15 at_size
		wait_for "kitty: insider shows $title at that size" 15 tui_page
		WANT_PX="$want" capture "$page-kitty"
		K get-text >"$OUT_D/$page-kitty.txt"
		kitty_stop

		# gui, at kitty's window size
		rm -f "$DUMP" "$WORK/shot.png" "$WORK/shot.png.req"
		spawn "$WORK/gui.out" "$WORK/insider-gui.err" env INSIDER_GUI_DUMP="$DUMP" INSIDER_GUI_SHOT="$WORK/shot.png" \
			"$BIN" --gui --demo=still --page "$page"
		GUI_PID="$SPAWNED" VIEW_PID="$SPAWNED"
		wait_for "gui: a frame was presented" 30 gui_frame_above 0
		wait_for "gui (pid $GUI_PID) is a window in sway" 15 window_px
		gui_page() { [[ "$(gui_rows)" == *"$title"* ]]; }
		# the window's pixels, its text and its own shot, all at kitty's size: a window that moved off it
		# meanwhile (winit may ask for its size again after the first configure) is taken again
		# each try that does not hold says why in gui-take.log
		gui_take() {
			local log="$OUT_D/$page-gui-take.log" frame size
			at_size || { echo "window ${WW:-?}x${WH:-?} at ${LX:-?},${LY:-?}, resized" >>"$log"; return 1; }
			gui_size_is "$want" || { echo "dump: $(gui_header size)" >>"$log"; return 1; }
			gui_page || { echo "dump shows no $title" >>"$log"; return 1; }
			LAST_SUM=''
			WANT_PX="$want" capture_once "$page-gui"
			WANT_PX="$want" capture_once "$page-gui" || { echo "captures differ or ${WW}x${WH}" >>"$log"; return 1; }
			# the text and the size it was drawn at from one read of the dump: one frame
			frame="$(cat "$DUMP")"
			size="$(sed -n 's/^size: //p' <<<"$frame")"
			[[ $size =~ ^[0-9]+x[0-9]+\ ${want}\ scale ]] || { echo "dump moved: $size" >>"$log"; return 1; }
			awk 'h && /^[a-z]+: / { next } { h = 0; print }' h=1 <<<"$frame" >"$WORK/gui.txt"
			IMAGES="$(sed -n 's/^images: //p' <<<"$frame")"
			rm -f "$WORK/shot.png"
			touch "$WORK/shot.png.req"
			local deadline=$((SECONDS + 10))
			until [ -s "$WORK/shot.png" ] && [ ! -e "$WORK/shot.png.req" ]; do
				[ "$SECONDS" -lt "$deadline" ] || { echo "no shot within 10 s" >>"$log"; return 1; }
				sleep 0.2
			done
			size="$(identify -format '%wx%h' "$WORK/shot.png")"
			[ "$size" = "$want" ] || { echo "shot $size" >>"$log"; return 1; }
			window_px && [ "${WW}x${WH}" = "$want" ] || { echo "window moved to ${WW}x${WH}" >>"$log"; return 1; }
		}
		wait_for "gui: window, text and shot all at $want px" 60 gui_take
		cp "$WORK/$page-gui.png" "$OUT_D/$page-gui.png"
		cp "$WORK/gui.txt" "$OUT_D/$page-gui.txt"
		cp "$WORK/shot.png" "$OUT_D/$page-shot.png"
		stop_pids "$GUI_PID"
		GUI_PID=''
		gui_gone() { ! sway_view >/dev/null 2>&1; }
		wait_for "gui's window is gone" 15 gui_gone

		local args=(--kitty "$OUT_D/$page-kitty.png" --kitty-text "$OUT_D/$page-kitty.txt"
			--cols "$COLS" --rows "$ROWS" --origin "$OX,$OY" --cell "$CW,$CH" --pad "$PAD" --scale "$SCALE"
			--backdrop "$BACKDROP" --alpha "$ALPHA" --bg "$KITTY_BG" --out "$OUT_D" --name "$page")
		if [ "$page" = summary ]; then
			if "$PARITY" self-check "${args[@]}"; then
				echo "ok: scale $SCALE: compare self-check (identical passes; shifted, opaque and wider fail)"
			else
				echo "e2e: FAILED — scale $SCALE: compare self-check: the thresholds do not catch a regression" >&2
				rc=1
			fi
		fi
		if "$PARITY" compare "${args[@]}" --gui "$OUT_D/$page-gui.png" --gui-text "$OUT_D/$page-gui.txt" \
			--shot "$OUT_D/$page-shot.png" --gui-grid "$GUI_GRID" --images "$IMAGES"; then
			RESULTS+=("scale $SCALE $page: passed")
		else
			RESULTS+=("scale $SCALE $page: FAILED (artifacts in $OUT_D)")
			rc=1
		fi
	done
	OUT_D="$top"
	return "$rc"
}

rc=0
run_scale 1 || rc=1
run_scale 2 || rc=1
echo "── parity ──"
printf '   %s\n' "${RESULTS[@]}"
[ "$rc" = 0 ] || { echo "e2e: parity FAILED — artifacts in $OUT_D" >&2; exit 1; }
echo "e2e: parity passed"
