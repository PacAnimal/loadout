#!/usr/bin/env bash
# End-to-end check of the real insider binary (TUI) in kitty on a virtual desktop:
#   testing/linux/e2e.sh x11   — kitty on Xvfb + openbox (X11)
#   testing/linux/e2e.sh sway  — kitty as a native Wayland client of sway nested on Xvfb (DISPLAY unset)
#   testing/linux/e2e.sh kwin  — the same on kwin_wayland nested on Xvfb
#   testing/linux/e2e.sh gnome — the same on gnome-shell --nested
# Runs inside the insider-linux image (testing/linux/Dockerfile); drives insider by keyboard and mouse
# through kitty remote control and asserts on the screen text and on screenshots.
#   INSIDER_BIN  binary to run (default /target/debug/insider)
#   OUT          artifacts go to $OUT/<desktop>/ (default /src/test-output/e2e)
# Every wait polls the real condition with a deadline; nothing sleeps to synchronise with app state.
set -euo pipefail
# shellcheck source=testing/linux/lib.sh
. "$(dirname "$0")/lib.sh"

e2e_init "${1:-x11}" "kitty e2e"
trap e2e_cleanup EXIT

SOCK="$WORK/kitty.sock"
# kitty only answers remote control from its own uid, so on Wayland it is driven as the session user
K() {
	if wayland; then
		as_user PATH="$PATH" kitty @ --to "unix:$SOCK" "$@"
	else
		kitty @ --to "unix:$SOCK" "$@"
	fi
}
screen() { K get-text 2>/dev/null; }
key() { K send-text -- "$1"; }
running() { [ ! -e "$WORK/insider.rc" ]; }
on_fail() {
	screen >"$OUT_D/failure-screen.txt" 2>/dev/null || true
	if [ -s "$WORK/insider.err" ]; then
		echo "--- insider stderr ---" >&2
		tail -n 40 "$WORK/insider.err" >&2
	fi
	echo "e2e: last screen in $OUT_D/failure-screen.txt" >&2
}

desktop_start
install_bin
start_marker
stress-ng --cpu 2 --timeout 120 >/dev/null 2>&1 &
E2E_PIDS+=($!)

kitty_args=(-o allow_remote_control=yes --listen-on "unix:$SOCK" -o font_size=11)
if wayland; then
	kitty_args+=(-o linux_display_server=wayland)
else
	kitty_args+=(--start-as=maximized -o linux_display_server=x11)
fi
spawn "$WORK/kitty.log" "$WORK/kitty.err" kitty "${kitty_args[@]}" \
	sh -c "'$BIN' 2>'$WORK/insider.err'; echo \$? > '$WORK/insider.rc'"
KITTY_PID="$SPAWNED"
VIEW_PID="$KITTY_PID"
wait_for "kitty remote control answers" 30 K ls

if [ "$DESKTOP" = sway ]; then
	wait_for "kitty (pid $KITTY_PID) is a native xdg_shell window in sway" 15 sway_is_xdg "$KITTY_PID"
elif wayland; then
	wait_for "kitty (pid $KITTY_PID) is a native Wayland window in $DESKTOP" 15 view_is_wayland "$KITTY_PID"
	# kwin and gnome open it at its default size: fill the output, as sway's tiling does
	view_maximize "$KITTY_PID" || fail "could not maximize kitty in $DESKTOP"
	filled() { view_geometry && [ "$VIEW_W" -gt 1200 ]; }
	wait_for "kitty fills $DESKTOP's output" 15 filled
	wait_for "kitty has the keyboard focus in $DESKTOP" 15 view_focused "$KITTY_PID"
else
	kitty_win() { VIEW_XID="$(xdotool search --class kitty | head -n 1)" && [ -n "$VIEW_XID" ]; }
	wait_for "kitty X window exists" 15 kitty_win
fi

# the kitty window and its cell grid
geometry() {
	view_geometry || return 1
	local ls
	ls="$(K ls)"
	COLS="$(printf '%s' "$ls" | grep -oE '"columns": *[0-9]+' | head -n 1 | grep -oE '[0-9]+$')"
	LINES_="$(printf '%s' "$ls" | grep -oE '"lines": *[0-9]+' | head -n 1 | grep -oE '[0-9]+$')"
	[ -n "$COLS" ] && [ -n "$LINES_" ] || return 1
	CELL_W=$((VIEW_W / COLS))
	CELL_H=$((VIEW_H / LINES_))
}

# --- 1+2. summary renders, sampling is live, memory and top cpu -------------------------------------
common_summary
shot summary

# --- 3. performance page ---------------------------------------------------------------------------
key 2
wait_for "performance page '[ PERFORMANCE ]' after key 2" 15 on_screen '[ PERFORMANCE ]'
wait_for "performance page '% UTILIZATION'" 15 on_screen '% UTILIZATION'
wait_for "performance page '[ DETAILS ]'" 15 on_screen '[ DETAILS ]'
nproc_want="$(nproc)"
wait_for "'Logical processors' equals nproc ($nproc_want)" 15 logical_is "$nproc_want"

# --- 4. kitty graphics really drawn ----------------------------------------------------------------
check "kitty window geometry and cell grid known" geometry
check_origin
echo "   window ${VIEW_W}x${VIEW_H}+${VIEW_X}+${VIEW_Y}, grid ${COLS}x${LINES_}, cell ${CELL_W}x${CELL_H}"
graph_box
graph_lit performance "$CELL_W" "$CELL_H"

# --- 5. mouse click on the sidebar -----------------------------------------------------------------
p_row="$(row_of '3 Processes')"
[ -n "$p_row" ] || fail "expected the sidebar entry '3 Processes' on screen"
p_col="$(col_of "$p_row" 'Processes')" || fail "could not locate 'Processes' on line $((p_row + 1))"
click_x=$(((p_col + 3) * CELL_W + CELL_W / 2)) click_y=$((p_row * CELL_H + CELL_H / 2))
view_click "$click_x" "$click_y"
wait_for "processes page '[ PROCESSES ]' after clicking sidebar cell ($p_col,$p_row) at ${click_x},${click_y}" 15 \
	on_screen '[ PROCESSES ]'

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
K send-key enter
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

# --- 8. resize ----------------------------------------------------------------------------------------
# relaid out, not just clipped: the panel title row ends in its own top-right corner at the new width
relaid() {
	local t l
	t="$(screen)" || return 1
	l="$(grep -F '[ PROCESSES ]' <<<"$t" | head -n 1)"
	l="${l%"${l##*[! ]}"}"
	[[ $l == *╮ ]] && [ "${#l}" -le "$COLS" ]
}
small() { geometry && [ "$VIEW_W" -le 900 ] && on_screen INSIDER && relaid && running; }
big() { geometry && [ "$VIEW_W" -gt 900 ]; }
if [ "$DESKTOP" = sway ]; then
	sway_resize "$KITTY_PID" 900 600 || fail "swaymsg could not float and resize kitty"
	wait_for "insider redrawn for 900x600 ('INSIDER', panel fits the new width) and still running" 15 small
	shot resized
	sway_unfloat "$KITTY_PID" || fail "swaymsg could not tile kitty again"
	wait_for "kitty window tiled to the full output again" 15 big
elif wayland; then
	view_resize "$KITTY_PID" 900 600
	wait_for "insider redrawn for 900x600 ('INSIDER', panel fits the new width) and still running" 15 small
	shot resized
	view_maximize "$KITTY_PID" || fail "could not maximize kitty in $DESKTOP again"
	wait_for "kitty window maximized again" 15 big
else
	# openbox ignores a size request on a maximized window, so leave the maximized state first
	K resize-os-window --action toggle-maximized
	unmaximized() { view_geometry && [ "$VIEW_W" -lt "$SCREEN_W" ]; }
	wait_for "kitty window leaves the maximized state" 15 unmaximized
	xdotool windowsize "$VIEW_XID" 900 600
	wait_for "insider redrawn for 900x600 ('INSIDER', panel fits the new width) and still running" 15 small
	shot resized
	K resize-os-window --action toggle-maximized
	wait_for "kitty window maximized again" 15 big
fi
key 1
wait_for "summary page renders again after restoring the size" 15 on_screen '[ SUMMARY ]'

# --- 9. settings ------------------------------------------------------------------------------------
key 4
wait_for "settings page '[ SETTINGS ]' after key 4" 15 on_screen '[ SETTINGS ]'
shot settings

# --- 10. quit ---------------------------------------------------------------------------------------
key q
wait_for "insider exits after 'q' ($WORK/insider.rc written)" 15 test -s "$WORK/insider.rc"
rc="$(tr -d '[:space:]' <"$WORK/insider.rc")"
[ "$rc" = 0 ] || fail "expected insider to exit 0, got $rc"
echo "ok: insider exited 0"
[ ! -s "$WORK/insider.err" ] || fail "expected empty insider stderr, got: $(head -c 2000 "$WORK/insider.err")"
echo "ok: insider stderr empty"
echo "e2e: passed"
