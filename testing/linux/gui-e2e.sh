#!/usr/bin/env bash
# End-to-end check of the native GUI front end (`loadout --gui`) on a virtual desktop:
#   testing/linux/gui-e2e.sh x11   — an X11 client of Xvfb + openbox (WAYLAND_DISPLAY unset)
#   testing/linux/gui-e2e.sh sway  — a native Wayland client of sway nested on Xvfb (DISPLAY unset, no xwayland)
#   testing/linux/gui-e2e.sh kwin  — the same on kwin_wayland nested on Xvfb
#   testing/linux/gui-e2e.sh gnome — the same on gnome-shell --nested (no Xwayland)
#   testing/linux/gui-e2e.sh hyprland — the same on Hyprland on a KMS device (testing/vm/hyprland.sh's machine)
# The GUI's test seam: LOADOUT_GUI_DUMP=<file> is atomically rewritten after every presented frame with
#   display: <wayland|x11|...>
#   renderer: <gpu <backend> <adapter>|cpu>
#   size: <cols>x<rows> <pxw>x<pxh> scale <f>
#   frame: <n>
#   <the screen's text rows, trailing spaces trimmed>
# Asserts on that file (polled with deadlines) and on screenshots of the Xvfb root window; input is xdotool
# on the Xvfb display (on Wayland, the nested compositor's window forwards it to the focused client). On
# hyprland, screenshots are grim and input is wtype, hyprctl and wlrctl (see testing/linux/lib.sh).
#   LOADOUT_BIN  binary to run (default /target/debug/loadout)
#   OUT          artifacts go to $OUT/<desktop>/ (default /src/test-output/e2e)
# Every wait polls the real condition with a deadline; nothing sleeps to synchronise with app state.
set -euo pipefail
# shellcheck source=testing/linux/lib.sh
. "$(dirname "$0")/lib.sh"

e2e_init "${1:-x11}" "gui e2e"
trap e2e_cleanup EXIT

case "$DESKTOP" in
	x11) WANT_DISPLAY=x11 ;;
	*) WANT_DISPLAY=wayland ;;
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
# graphics-accelerated: wgpu on whatever adapter the desktop offers (lavapipe/llvmpipe in a VM or container)
renderer_is_gpu() { [[ "$(header renderer)" == gpu\ * ]]; }
# SIZE_COLS SIZE_ROWS SIZE_W SIZE_H SIZE_SCALE from the size line
size() {
	local s
	s="$(header size)"
	[[ $s =~ ^([0-9]+)x([0-9]+)\ ([0-9]+)x([0-9]+)\ scale\ ([0-9.]+)$ ]] || return 1
	SIZE_COLS="${BASH_REMATCH[1]}" SIZE_ROWS="${BASH_REMATCH[2]}"
	SIZE_W="${BASH_REMATCH[3]}" SIZE_H="${BASH_REMATCH[4]}" SIZE_SCALE="${BASH_REMATCH[5]}"
	[ "$SIZE_COLS" -gt 0 ] && [ "$SIZE_ROWS" -gt 0 ]
}
# cell size and the grid's top left (inside the padding, centred as kitty's) in physical pixels, from the dump
cells() {
	size || return 1
	[[ "$(header cell)" =~ ^([0-9]+)x([0-9]+)\ at\ ([0-9]+),([0-9]+)$ ]] || return 1
	CELL_W="${BASH_REMATCH[1]}" CELL_H="${BASH_REMATCH[2]}" CELL_X="${BASH_REMATCH[3]}" CELL_Y="${BASH_REMATCH[4]}"
	[ "$CELL_W" -gt 0 ] && [ "$CELL_H" -gt 0 ]
}
on_fail() {
	dump >"$OUT_D/failure-dump.txt" 2>/dev/null || true
	if [ -s "$WORK/loadout.err" ]; then
		echo "--- loadout stderr ---" >&2
		tail -n 40 "$WORK/loadout.err" >&2
	fi
	echo "e2e: last dump in $OUT_D/failure-dump.txt" >&2
}

# key KEYS — typed text; press KEYSYM — one named key (Return, Escape)
key() { type_keys "$1"; }
press() { press_key "$1"; }

# start_gui ERR [VAR=value...] — loadout --gui with the dump on, as the session user; GUI_PID
start_gui() {
	local err="$1"; shift
	rm -f "$DUMP"
	spawn "$WORK/loadout.out" "$err" env "$@" LOADOUT_GUI_DUMP="$DUMP" "$BIN" --gui
	GUI_PID="$SPAWNED"
	VIEW_PID="$GUI_PID"
}
# gui_window — the app window is known and has the input focus
gui_window() {
	if [ "$DESKTOP" = sway ]; then
		local v
		v="$(sway_view)" && [ "$(cut -d' ' -f7 <<<"$v")" = "$GUI_PID" ] && [ "$(cut -d' ' -f8 <<<"$v")" = true ]
	elif wayland; then
		view_focused "$GUI_PID"
	else
		VIEW_XID="$(xdotool search --onlyvisible --pid "$GUI_PID" | head -n 1)"
		# winit's default WM_CLASS is the binary name, should _NET_WM_PID be missing
		[ -n "$VIEW_XID" ] || VIEW_XID="$(xdotool search --onlyvisible --classname '^loadout$' | head -n 1)"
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
if wayland; then
	start_gui "$WORK/wayland-debug.log" WAYLAND_DEBUG=client
else
	start_gui "$WORK/probe.err"
fi
wait_for "probe: dump says 'display: $WANT_DISPLAY'" 30 display_is "$WANT_DISPLAY"
wait_for "probe: a frame was presented" 15 frame_above 0
if wayland; then
	# libwayland's client log: "-> xdg_surface#14.get_toplevel(new id xdg_toplevel#15)" ('@' before 1.22)
	created() { grep -qE 'xdg_surface[@#][0-9]+\.get_toplevel\(new id xdg_toplevel[@#][0-9]+' "$WORK/wayland-debug.log"; }
	configured() { grep -qE 'xdg_toplevel[@#][0-9]+\.configure\(' "$WORK/wayland-debug.log"; }
	check "probe: WAYLAND_DEBUG log shows an xdg_toplevel being created" created
	check "probe: WAYLAND_DEBUG log shows the compositor configuring that xdg_toplevel" configured
	if [ "$DESKTOP" = sway ]; then
		wait_for "probe: loadout (pid $GUI_PID) is a native xdg_shell window in sway's tree" 15 sway_is_xdg "$GUI_PID"
	else
		wait_for "probe: $DESKTOP reports loadout (pid $GUI_PID) as a native Wayland window" 15 view_is_wayland "$GUI_PID"
	fi
fi
kill -TERM "$GUI_PID"
wait_for "probe: loadout exits on SIGTERM" 15 exited "$GUI_PID"
gui_exit_status
[ "$GUI_RC" = 0 ] || fail "probe: expected loadout to exit 0 on SIGTERM, got $GUI_RC"
echo "ok: probe: loadout exited 0 on SIGTERM"

# --- 2. main run ------------------------------------------------------------------------------------
start_marker
stress-ng --cpu 2 --timeout 120 >/dev/null 2>&1 &
E2E_PIDS+=($!)
start_gui "$WORK/loadout.err"
wait_for "dump says 'display: $WANT_DISPLAY'" 30 display_is "$WANT_DISPLAY"
wait_for "dump has a 'size:' line" 15 size
echo "   size: $(header size)"
check "dump says 'renderer: gpu …' (the GPU renderer, not the CPU fallback)" renderer_is_gpu
echo "   renderer: $(header renderer)"
wait_for "loadout's window is mapped and focused" 20 gui_window
# windowBlur is offered exactly where the compositor can blur for a client: KWin's or the ext background effect
# protocol among the probe's Wayland globals, KWin's blur property on the root window on X11 (its announcement)
# shellcheck disable=SC2119 # no prefix: xprop runs here
blur_offered() { if wayland; then blur_offered_wayland "$WORK/wayland-debug.log"; else blur_offered_x11; fi; }
if blur_offered; then BLUR_WANT='available, level 0, shown 0'; else BLUR_WANT=unavailable; fi
blur_is() { [ "$(header blur)" = "$BLUR_WANT" ]; }
wait_for "dump says 'blur: $BLUR_WANT', as $DESKTOP offers blur to clients or not" 15 blur_is
if [ "$DESKTOP" = x11 ]; then
	# the window's first size is the toolkit's choice; start from a known large one (sway tiles it full-output)
	xdotool windowsize "$VIEW_XID" 1400 900
	large() { size && [ "$SIZE_W" = 1400 ] && [ "$SIZE_H" = 900 ]; }
	wait_for "size line shows the 1400x900 window" 15 large
elif [ "$DESKTOP" = kwin ] || [ "$DESKTOP" = gnome ]; then
	# kwin and gnome open it at its own default size: fill the output, as sway's and Hyprland's tiling does
	view_maximize "$GUI_PID" || fail "could not maximize loadout in $DESKTOP"
	filled() { size && [ "$SIZE_W" -gt 1200 ]; }
	wait_for "loadout fills $DESKTOP's output (size line wider than 1200 px)" 15 filled
	wait_for "loadout's window still has the focus" 10 gui_window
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
check_origin
echo "   window ${VIEW_W}x${VIEW_H}+${VIEW_X}+${VIEW_Y}, grid ${SIZE_COLS}x${SIZE_ROWS}, cell ${CELL_W}x${CELL_H} from ${CELL_X},${CELL_Y}, scale $SIZE_SCALE"
# cross-check: the compositor's client surface is exactly the size the GUI says it draws
if [ "$DESKTOP" = x11 ]; then
	[ "$VIEW_W" = "$SIZE_W" ] && [ "$VIEW_H" = "$SIZE_H" ] ||
		echo "   note: window ${VIEW_W}x${VIEW_H} differs from the dump's ${SIZE_W}x${SIZE_H} pixels"
else
	[ "$VIEW_W" = "$SIZE_W" ] && [ "$VIEW_H" = "$SIZE_H" ] ||
		fail "$DESKTOP's client surface ${VIEW_W}x${VIEW_H} is not the dump's ${SIZE_W}x${SIZE_H} pixels"
	echo "ok: $DESKTOP's client surface matches the dump's ${SIZE_W}x${SIZE_H} pixels"
fi
# the graph shows a hover readout under the pointer: park it on the wordmark, then wait for the redraw
f="$(frame)"
view_hover 2 2
wait_for "a frame after parking the pointer off the graph" 15 frame_above "$f"
graph_box
graph_lit performance "$CELL_W" "$CELL_H" "$CELL_X" "$CELL_Y"

# --- 5. processes page by a mouse click on the sidebar ------------------------------------------------
p_row="$(row_of '3 Processes')"
[ -n "$p_row" ] || fail "expected the sidebar entry '3 Processes' on screen"
p_col="$(col_of "$p_row" 'Processes')" || fail "could not locate 'Processes' on line $((p_row + 1))"
click_x=$((CELL_X + (p_col + 3) * CELL_W + CELL_W / 2)) click_y=$((CELL_Y + p_row * CELL_H + CELL_H / 2))
view_click "$click_x" "$click_y"
wait_for "processes page '[ PROCESSES ]' after clicking sidebar cell ($p_col,$p_row) at ${click_x},${click_y}" 15 \
	on_screen '[ PROCESSES ]'
check "page text changed: '[ PERFORMANCE ]' is gone" not_on_screen '[ PERFORMANCE ]'

# --- 6+7. the filter finds the marker and narrows the table, then end the marker through the UI --------
# the unfiltered page shows only what fits: the marker may be below the fold on a busy machine, so its
# listing is proven by the filter, which must keep it and show fewer rows than the full first screen
several() { ROWS_BEFORE="$(process_rows)" && [ "$ROWS_BEFORE" -gt 1 ]; }
wait_for "processes page lists several process rows before filtering" 15 several
rows_before="$ROWS_BEFORE"
shot processes
echo "   $rows_before process rows before filtering"
key /
wait_for "filter bar opens after '/'" 10 on_screen 'FILTER'
key e2e-marker
narrowed() { local n; n="$(process_rows)" && [ "$n" -lt "$rows_before" ] && marker_row; }
wait_for "filter 'e2e-marker' lists e2e-marker (PID $MARKER_PID, user $SESSION_USER) in fewer than $rows_before rows" \
	10 narrowed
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

# --- 7b. the Settings page's step arrows, clicked -------------------------------------------------------
key 4
wait_for "settings page '[ SETTINGS ]' after key 4" 15 on_screen '[ SETTINGS ]'
transparency_is() { local t; t="$(screen | grep -F 'Window transparency')" && [[ "$t" == *"‹ $1 ›"* ]]; }
wait_for "settings page shows 'Window transparency (GUI) ‹ 15 % ›'" 15 transparency_is '15 %'
check "cell grid known from the size line" cells
# arrow GLYPH — a click in the middle of GLYPH's cell on the Window transparency row
arrow() {
	local row col
	if ! row="$(row_of 'Window transparency')" || ! col="$(col_of "$row" "$1")"; then
		fail "no $1 on the Window transparency row"
	fi
	view_click "$((CELL_X + col * CELL_W + CELL_W / 2))" "$((CELL_Y + row * CELL_H + CELL_H / 2))"
}
arrow '‹'
wait_for "a click on ‹ steps the transparency down to 10 %" 10 transparency_is '10 %'
arrow '›'
wait_for "a click on › steps it back up to 15 %" 10 transparency_is '15 %'
shot settings

# --- 8. resize changes the size line ------------------------------------------------------------------
size || fail "no size line before resizing"
size0="$(header size)"
want_w=900 want_h=600
[ "$SIZE_W" != "$want_w" ] || want_w=1000 want_h=650
if [ "$DESKTOP" = sway ]; then
	sway_resize "$GUI_PID" "$want_w" "$want_h" || fail "swaymsg could not float and resize loadout"
elif wayland; then
	# kwin, gnome, hyprland: re-applied until the compositor reports the content size
	view_resize "$GUI_PID" "$want_w" "$want_h"
else
	xdotool windowsize "$VIEW_XID" "$want_w" "$want_h"
fi
# relaid out, not just clipped: no text row is wider than the new grid, and the frame shows LOADOUT
resized() {
	size && [ "$(header size)" != "$size0" ] && [ "$SIZE_W" -le "$want_w" ] && [ "$SIZE_H" -le "$want_h" ] || return 1
	local t
	t="$(screen)" && grep -qF LOADOUT <<<"$t" &&
		[ "$(LC_ALL=C.UTF-8 wc -L <<<"$t")" -le "$SIZE_COLS" ] &&
		[ "$(wc -l <<<"$t")" -le "$SIZE_ROWS" ]
}
wait_for "size line changes from '$size0' to fit ${want_w}x${want_h} and the screen is relaid out" 15 resized
echo "   size: $(header size)"
resized_px="${SIZE_W}x${SIZE_H}"
shot resized
dump >"$OUT_D/resized-dump.txt"

# --- 9. quit ------------------------------------------------------------------------------------------
check "loadout is still running" kill -0 "$GUI_PID"
wait_for "loadout's window has the input focus" 10 gui_window
key q
wait_for "loadout exits after 'q'" 15 exited "$GUI_PID"
gui_exit_status
[ "$GUI_RC" = 0 ] || fail "expected loadout to exit 0, got $GUI_RC"
echo "ok: loadout exited 0"
err="$(cat "$WORK/loadout.err")"
[ "$err" = "loadout: gui display $WANT_DISPLAY" ] ||
	fail "expected stderr to be only 'loadout: gui display $WANT_DISPLAY', got: $(head -c 2000 "$WORK/loadout.err")"
echo "ok: loadout stderr is only 'loadout: gui display $WANT_DISPLAY'"

# --- 10. the GPU lost at runtime: the same window goes on with the CPU painter ----------------------
# LOADOUT_GUI_FAIL_GPU_AFTER destroys the GPU device after 3 presented frames, as a driver reset would
if [ "$DESKTOP" = x11 ]; then
	start_gui "$WORK/fallback.err" LOADOUT_GUI_FAIL_GPU_AFTER=3 LOADOUT_GUI_SHOT="$WORK/fallback.png"
	renderer_is_cpu() { [ "$(header renderer)" = cpu ]; }
	wait_for "fallback: dump switches to 'renderer: cpu'" 30 renderer_is_cpu
	f0="$(frame)"
	wait_for "fallback: the CPU painter keeps presenting (frame after $f0)" 15 frame_above "$f0"
	wait_for "fallback: loadout's window is mapped" 20 gui_window
	# 'q' above saved the window's placement for this monitor configuration (settings windowPlacements)
	restored() { size && [ "${SIZE_W}x${SIZE_H}" = "$resized_px" ]; }
	wait_for "fallback: the window opens at the size it was closed with ($resized_px)" 15 restored
	# the canvas the CPU painter presents, served on request
	shot_served() { [ -s "$WORK/fallback.png" ] && [ ! -e "$WORK/fallback.png.req" ]; }
	touch "$WORK/fallback.png.req"
	wait_for "fallback: LOADOUT_GUI_SHOT served from the CPU canvas" 15 shot_served
	canvas_lit() {
		LIT="$(convert "$WORK/fallback.png" -colorspace Gray -threshold 12% -format '%[fx:mean]' info:)" &&
			awk -v m="$LIT" 'BEGIN { exit !(m > 0.005) }'
	}
	check "fallback: the served canvas is not blank" canvas_lit
	echo "   canvas lit fraction $LIT"
	# and the pixels reached the window: the X server's copy of it is not blank either
	window_lit() {
		import -window "$VIEW_XID" "$OUT_D/fallback-window.png" 2>/dev/null &&
			LIT="$(convert "$OUT_D/fallback-window.png" -colorspace Gray -threshold 12% -format '%[fx:mean]' info:)" &&
			awk -v m="$LIT" 'BEGIN { exit !(m > 0.005) }'
	}
	wait_for "fallback: the window shows the CPU frames (screenshot lit)" 15 window_lit
	echo "   window lit fraction $LIT"
	kill -TERM "$GUI_PID"
	wait_for "fallback: loadout exits on SIGTERM" 15 exited "$GUI_PID"
	gui_exit_status
	[ "$GUI_RC" = 0 ] || fail "fallback: expected loadout to exit 0 on SIGTERM, got $GUI_RC"
	# stderr: the display line, then the one line reporting the switch
	fallback_err() {
		[ "$(sed -n 1p "$WORK/fallback.err")" = "loadout: gui display $WANT_DISPLAY" ] &&
			[ "$(wc -l <"$WORK/fallback.err")" -eq 2 ] &&
			sed -n 2p "$WORK/fallback.err" | grep -q '^loadout: gui renderer cpu (gpu device lost'
	}
	check "fallback: stderr is the display line and one 'gui renderer cpu (gpu device lost …)' line" fallback_err
fi
echo "e2e: passed"
