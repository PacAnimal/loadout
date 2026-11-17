#!/usr/bin/env bash
# End-to-end check of the native GUI front end (`insider --gui`) on a virtual desktop:
#   testing/linux/gui-e2e.sh x11   — an X11 client of Xvfb + openbox (WAYLAND_DISPLAY unset)
#   testing/linux/gui-e2e.sh sway  — a native Wayland client of sway nested on Xvfb (DISPLAY unset, no xwayland)
# The GUI's test seam: INSIDER_GUI_DUMP=<file> is atomically rewritten after every presented frame with
#   display: <wayland|x11|...>
#   size: <cols>x<rows> <pxw>x<pxh> scale <f>
#   frame: <n>
#   <the screen's text rows, trailing spaces trimmed>
# Asserts on that file (polled with deadlines) and on screenshots of the Xvfb root window; input is xdotool
# on the Xvfb display (on sway, the nested compositor's window forwards it to the focused client).
#   INSIDER_BIN  binary to run (default /target/debug/insider)
#   OUT          artifacts go to $OUT/<desktop>/ (default /src/test-output/e2e)
# Every wait polls the real condition with a deadline; nothing sleeps to synchronise with app state.
set -euo pipefail
# shellcheck source=testing/linux/lib.sh
. "$(dirname "$0")/lib.sh"

e2e_init "${1:-x11}" "gui e2e"
trap e2e_cleanup EXIT

case "$DESKTOP" in
	x11) WANT_DISPLAY=x11 ;;
	sway) WANT_DISPLAY=wayland ;;
esac
DUMP="$WORK/gui.dump"
GUI_PID=''

dump() { cat "$DUMP" 2>/dev/null; }
header() { dump | sed -n "s/^$1: //p" | head -n 1; }
# the text rows: everything after the leading "name: value" header lines
screen() { [ -s "$DUMP" ] && awk 'h && /^[a-z]+: / { next } { h = 0; print }' h=1 "$DUMP"; }
frame() { header frame | grep -xE '[0-9]+'; }
frame_above() { local f; f="$(frame)" && [ "$f" -gt "$1" ]; }
display_is() { [ "$(header display)" = "$1" ]; }
# SIZE_COLS SIZE_ROWS SIZE_W SIZE_H SIZE_SCALE from the size line
size() {
	local s
	s="$(header size)"
	[[ $s =~ ^([0-9]+)x([0-9]+)\ ([0-9]+)x([0-9]+)\ scale\ ([0-9.]+)$ ]] || return 1
	SIZE_COLS="${BASH_REMATCH[1]}" SIZE_ROWS="${BASH_REMATCH[2]}"
	SIZE_W="${BASH_REMATCH[3]}" SIZE_H="${BASH_REMATCH[4]}" SIZE_SCALE="${BASH_REMATCH[5]}"
	[ "$SIZE_COLS" -gt 0 ] && [ "$SIZE_ROWS" -gt 0 ]
}
# cell size in physical pixels, assuming the grid starts at the top-left of the surface
cells() {
	size || return 1
	CELL_W=$((SIZE_W / SIZE_COLS)) CELL_H=$((SIZE_H / SIZE_ROWS))
	[ "$CELL_W" -gt 0 ] && [ "$CELL_H" -gt 0 ]
}
on_fail() {
	dump >"$OUT_D/failure-dump.txt" 2>/dev/null || true
	if [ -s "$WORK/insider.err" ]; then
		echo "--- insider stderr ---" >&2
		tail -n 40 "$WORK/insider.err" >&2
	fi
	echo "e2e: last dump in $OUT_D/failure-dump.txt" >&2
}

# key KEYS — typed text; press KEYSYM — one named key (Return, Escape)
key() { xdotool type --delay 40 -- "$1"; }
press() { xdotool key "$1"; }

# start_gui ERR [VAR=value...] — insider --gui with the dump on, as the session user; GUI_PID
start_gui() {
	local err="$1"; shift
	rm -f "$DUMP"
	spawn "$WORK/insider.out" "$err" env "$@" INSIDER_GUI_DUMP="$DUMP" "$BIN" --gui
	GUI_PID="$SPAWNED"
}
# gui_window — the app window is known and has the input focus
gui_window() {
	if [ "$DESKTOP" = sway ]; then
		local v
		v="$(sway_view)" && [ "$(cut -d' ' -f7 <<<"$v")" = "$GUI_PID" ] && [ "$(cut -d' ' -f8 <<<"$v")" = true ]
	else
		VIEW_XID="$(xdotool search --onlyvisible --pid "$GUI_PID" | head -n 1)"
		# winit's default WM_CLASS is the binary name, should _NET_WM_PID be missing
		[ -n "$VIEW_XID" ] || VIEW_XID="$(xdotool search --onlyvisible --classname '^insider$' | head -n 1)"
		[ -n "$VIEW_XID" ] || return 1
		[ "$(xdotool getwindowfocus)" = "$VIEW_XID" ] || { xdotool windowactivate "$VIEW_XID"; return 1; }
	fi
}
gui_exit_status() {
	GUI_RC=0
	wait "$GUI_PID" || GUI_RC=$?
}

desktop_start
install_bin

# --- 1. probe run: the display back end is the desktop's, and SIGTERM exits 0 -----------------------
if [ "$DESKTOP" = sway ]; then
	start_gui "$WORK/wayland-debug.log" WAYLAND_DEBUG=client
else
	start_gui "$WORK/probe.err"
fi
wait_for "probe: dump says 'display: $WANT_DISPLAY'" 30 display_is "$WANT_DISPLAY"
wait_for "probe: a frame was presented" 15 frame_above 0
if [ "$DESKTOP" = sway ]; then
	# libwayland's client log: "-> xdg_surface#14.get_toplevel(new id xdg_toplevel#15)" ('@' before 1.22)
	created() { grep -qE 'xdg_surface[@#][0-9]+\.get_toplevel\(new id xdg_toplevel[@#][0-9]+' "$WORK/wayland-debug.log"; }
	configured() { grep -qE 'xdg_toplevel[@#][0-9]+\.configure\(' "$WORK/wayland-debug.log"; }
	check "probe: WAYLAND_DEBUG log shows an xdg_toplevel being created" created
	check "probe: WAYLAND_DEBUG log shows the compositor configuring that xdg_toplevel" configured
	wait_for "probe: insider (pid $GUI_PID) is a native xdg_shell window in sway's tree" 15 sway_is_xdg "$GUI_PID"
fi
kill -TERM "$GUI_PID"
wait_for "probe: insider exits on SIGTERM" 15 exited "$GUI_PID"
gui_exit_status
[ "$GUI_RC" = 0 ] || fail "probe: expected insider to exit 0 on SIGTERM, got $GUI_RC"
echo "ok: probe: insider exited 0 on SIGTERM"

# --- 2. main run ------------------------------------------------------------------------------------
start_marker
stress-ng --cpu 2 --timeout 120 >/dev/null 2>&1 &
E2E_PIDS+=($!)
start_gui "$WORK/insider.err"
wait_for "dump says 'display: $WANT_DISPLAY'" 30 display_is "$WANT_DISPLAY"
wait_for "dump has a 'size:' line" 15 size
echo "   size: $(header size)"
wait_for "insider's window is mapped and focused" 20 gui_window
if [ "$DESKTOP" = x11 ]; then
	# the window's first size is the toolkit's choice; start from a known large one (sway tiles it full-output)
	xdotool windowsize "$VIEW_XID" 1400 900
	large() { size && [ "$SIZE_W" = 1400 ] && [ "$SIZE_H" = 900 ]; }
	wait_for "size line shows the 1400x900 window" 15 large
fi
wait_for "dump shows a frame number" 15 frame
frame0="$(frame)"
wait_for "frame counter increases past $frame0" 15 frame_above "$frame0"

# --- 3. summary: CPU and memory data ------------------------------------------------------------------
common_summary
shot summary
dump >"$OUT_D/summary-dump.txt"

# --- 4. performance page by keyboard, graph lit in pixels ---------------------------------------------
key 2
wait_for "performance page '[ PERFORMANCE ]' after key 2" 15 on_screen '[ PERFORMANCE ]'
wait_for "performance page '% UTILIZATION'" 15 on_screen '% UTILIZATION'
wait_for "performance page '[ DETAILS ]'" 15 on_screen '[ DETAILS ]'
check "page text changed: '[ SUMMARY ]' is gone" not_on_screen '[ SUMMARY ]'
nproc_want="$(nproc)"
wait_for "'Logical processors' equals nproc ($nproc_want)" 15 logical_is "$nproc_want"
check "cell grid known from the size line" cells
check "window geometry known" view_geometry
echo "   window ${VIEW_W}x${VIEW_H}+${VIEW_X}+${VIEW_Y}, grid ${SIZE_COLS}x${SIZE_ROWS}, cell ${CELL_W}x${CELL_H}, scale $SIZE_SCALE"
[ "$VIEW_W" = "$SIZE_W" ] && [ "$VIEW_H" = "$SIZE_H" ] ||
	echo "   note: window ${VIEW_W}x${VIEW_H} differs from the dump's ${SIZE_W}x${SIZE_H} pixels"
# the graph shows a hover readout under the pointer: park it on the wordmark, then wait for the redraw
f="$(frame)"
view_hover 2 2
wait_for "a frame after parking the pointer off the graph" 15 frame_above "$f"
graph_box
graph_lit performance "$CELL_W" "$CELL_H"

# --- 5. processes page by a mouse click on the sidebar ------------------------------------------------
p_row="$(row_of '3 Processes')"
[ -n "$p_row" ] || fail "expected the sidebar entry '3 Processes' on screen"
p_col="$(col_of "$p_row" 'Processes')" || fail "could not locate 'Processes' on line $((p_row + 1))"
click_x=$(((p_col + 3) * CELL_W + CELL_W / 2)) click_y=$((p_row * CELL_H + CELL_H / 2))
view_click "$click_x" "$click_y"
wait_for "processes page '[ PROCESSES ]' after clicking sidebar cell ($p_col,$p_row) at ${click_x},${click_y}" 15 \
	on_screen '[ PROCESSES ]'
check "page text changed: '[ PERFORMANCE ]' is gone" not_on_screen '[ PERFORMANCE ]'

# --- 6. the marker process is listed ------------------------------------------------------------------
wait_for "processes page lists 'e2e-marker' with PID $MARKER_PID and user $SESSION_USER" 15 marker_row
shot processes
rows_before="$(process_rows)"
[ "$rows_before" -gt 1 ] || fail "expected several process rows before filtering, saw $rows_before"
echo "   $rows_before process rows before filtering"

# --- 7. filter narrows, then end the marker through the UI --------------------------------------------
key /
wait_for "filter bar opens after '/'" 10 on_screen 'FILTER'
key e2e-marker
narrowed() { local n; n="$(process_rows)" && [ "$n" -lt "$rows_before" ] && marker_row; }
wait_for "filter 'e2e-marker' narrows the table below $rows_before rows and keeps the marker" 10 narrowed
echo "   $(process_rows) process rows after filtering"
shot filtered
press Return
wait_for "filter bar closes on Enter" 10 not_on_screen '▏'
# a filter keeps a match's ancestors as context rows above it (tree view), so the single match is the last row
key G
key e
wait_for "confirmation '[ END 1 PROCESS? ]' after 'e'" 10 on_screen '[ END 1 PROCESS? ]'
wait_for "confirmation names e2e-marker (PID $MARKER_PID), not another row" 5 on_screen "e2e-marker (PID $MARKER_PID)"
shot confirm
key y
wait_for "marker PID $MARKER_PID is gone after confirming End task" 15 exited "$MARKER_PID"
wait_for "confirmation dialog closed" 10 not_on_screen 'END 1 PROCESS?'

# --- 8. resize changes the size line ------------------------------------------------------------------
size || fail "no size line before resizing"
size0="$(header size)"
want_w=900 want_h=600
[ "$SIZE_W" != "$want_w" ] || want_w=1000 want_h=650
if [ "$DESKTOP" = sway ]; then
	sway_resize "$GUI_PID" "$want_w" "$want_h" || fail "swaymsg could not float and resize insider"
else
	xdotool windowsize "$VIEW_XID" "$want_w" "$want_h"
fi
# relaid out, not just clipped: no text row is wider than the new grid, and the frame shows INSIDER
resized() {
	size && [ "$(header size)" != "$size0" ] && [ "$SIZE_W" -le "$want_w" ] && [ "$SIZE_H" -le "$want_h" ] || return 1
	local t
	t="$(screen)" && grep -qF INSIDER <<<"$t" &&
		[ "$(LC_ALL=C.UTF-8 wc -L <<<"$t")" -le "$SIZE_COLS" ] &&
		[ "$(wc -l <<<"$t")" -le "$SIZE_ROWS" ]
}
wait_for "size line changes from '$size0' to fit ${want_w}x${want_h} and the screen is relaid out" 15 resized
echo "   size: $(header size)"
shot resized
dump >"$OUT_D/resized-dump.txt"

# --- 9. quit ------------------------------------------------------------------------------------------
check "insider is still running" kill -0 "$GUI_PID"
wait_for "insider's window has the input focus" 10 gui_window
key q
wait_for "insider exits after 'q'" 15 exited "$GUI_PID"
gui_exit_status
[ "$GUI_RC" = 0 ] || fail "expected insider to exit 0, got $GUI_RC"
echo "ok: insider exited 0"
err="$(cat "$WORK/insider.err")"
[ "$err" = "insider: gui display $WANT_DISPLAY" ] ||
	fail "expected stderr to be only 'insider: gui display $WANT_DISPLAY', got: $(head -c 2000 "$WORK/insider.err")"
echo "ok: insider stderr is only 'insider: gui display $WANT_DISPLAY'"
echo "e2e: passed"
