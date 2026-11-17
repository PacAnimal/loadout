#!/usr/bin/env bash
# End-to-end check of the real insider binary in kitty on a virtual X desktop (Xvfb + openbox).
# Runs inside the insider-linux image (testing/linux/Dockerfile); drives insider by keyboard and mouse
# through kitty remote control and asserts on the screen text and on screenshots.
#   INSIDER_BIN  binary to run (default /target/debug/insider)
#   OUT          where screenshots and screen dumps go (default /src/test-output/e2e)
# Every wait polls the real condition with a deadline; nothing sleeps to synchronise with app state.
set -euo pipefail

INSIDER_BIN="${INSIDER_BIN:-/target/debug/insider}"
OUT="${OUT:-/src/test-output/e2e}"
SOCK=/tmp/kitty.sock
MARKER=/tmp/e2e-marker
mkdir -p "$OUT"
rm -f "$OUT"/failure*
rm -f /tmp/insider.rc /tmp/insider.err "$SOCK"

pids=()
cleanup() {
	local p
	for p in "${pids[@]}"; do kill "$p" 2>/dev/null || true; done
	pkill -f "$MARKER" 2>/dev/null || true
	wait 2>/dev/null || true
}
trap cleanup EXIT

K() { kitty @ --to "unix:$SOCK" "$@"; }
screen() { K get-text 2>/dev/null; }
shot() { import -window root "$OUT/$1.png" 2>/dev/null || true; }

fail() {
	echo "e2e: FAILED — $*" >&2
	screen >"$OUT/failure-screen.txt" 2>/dev/null || true
	shot failure
	if [ -s /tmp/insider.err ]; then
		echo "--- insider stderr ---" >&2
		tail -n 40 /tmp/insider.err >&2
	fi
	echo "e2e: last screen in $OUT/failure-screen.txt, screenshot $OUT/failure.png" >&2
	exit 1
}

# wait_for DESCRIPTION TIMEOUT_S COMMAND... — polls COMMAND every 0.2 s until it succeeds
wait_for() {
	local what="$1" timeout="$2"; shift 2
	local deadline=$((SECONDS + timeout))
	until "$@" >/dev/null 2>&1; do
		if [ "$SECONDS" -ge "$deadline" ]; then
			fail "timed out after ${timeout}s waiting for: $what"
		fi
		sleep 0.2
	done
	echo "ok: $what"
}

check() {
	local what="$1"; shift
	"$@" >/dev/null 2>&1 || fail "$what"
	echo "ok: $what"
}

on_screen() { local t; t="$(screen)" && grep -qF -- "$1" <<<"$t"; }
not_on_screen() { local t; t="$(screen)" && ! grep -qF -- "$1" <<<"$t"; }
running() { [ ! -e /tmp/insider.rc ]; }
key() { K send-text -- "$1"; }

# --- virtual desktop -------------------------------------------------------------------------------
Xvfb :99 -screen 0 1600x1000x24 -nolisten tcp >/tmp/xvfb.log 2>&1 &
pids+=($!)
export DISPLAY=:99
wait_for "Xvfb answers on :99" 20 xdpyinfo
openbox >/tmp/openbox.log 2>&1 &
pids+=($!)
wm_ready() { xprop -root _NET_SUPPORTING_WM_CHECK | grep -q 'window id'; }
wait_for "openbox manages the display" 20 wm_ready

cp /bin/sleep "$MARKER"
"$MARKER" 600 &
pids+=($!)
stress-ng --cpu 2 --timeout 120 >/dev/null 2>&1 &
pids+=($!)

kitty -o allow_remote_control=yes --listen-on "unix:$SOCK" --start-as=maximized -o font_size=11 \
	sh -c "$INSIDER_BIN 2>/tmp/insider.err; echo \$? > /tmp/insider.rc" >/tmp/kitty.log 2>&1 &
pids+=($!)
wait_for "kitty remote control answers" 30 K ls

# --- helpers over the screen text ------------------------------------------------------------------
# status-bar field value after LABEL, e.g. "Generation 42" → 42
generation() { screen | grep -oE 'Generation [0-9]+' | tail -n 1 | grep -oE '[0-9]+'; }
generation_above() { local g; g="$(generation)" && [ "$g" -gt "$1" ]; }
status_cpu() { screen | grep -F 'Generation' | grep -oE 'CPU +[0-9]+([.][0-9]+)? ?%' | grep -oE '[0-9]+([.][0-9]+)?'; }
cpu_positive() { local c; c="$(status_cpu)" && awk -v c="$c" 'BEGIN { exit !(c > 0) }'; }

# the kitty X window and its cell grid
kitty_win() { xdotool search --class kitty | head -n 1; }
geometry() {
	local id="$1"
	WIN_WIDTH='' WIN_HEIGHT=''
	eval "$(xdotool getwindowgeometry --shell "$id" | grep -E '^(WIDTH|HEIGHT)=' | sed 's/^/WIN_/')"
	local ls
	ls="$(K ls)"
	COLS="$(printf '%s' "$ls" | grep -oE '"columns": *[0-9]+' | head -n 1 | grep -oE '[0-9]+$')"
	LINES_="$(printf '%s' "$ls" | grep -oE '"lines": *[0-9]+' | head -n 1 | grep -oE '[0-9]+$')"
	[ -n "$WIN_WIDTH" ] && [ -n "$COLS" ] && [ -n "$LINES_" ] || return 1
	CELL_W=$((WIN_WIDTH / COLS))
	CELL_H=$((WIN_HEIGHT / LINES_))
}

# 0-based row of the first screen line containing TEXT
row_of() { local t; t="$(screen)" && awk -v s="$1" 'index($0, s) { print NR - 1; exit }' <<<"$t"; }
# 0-based column (in characters) of TEXT on line ROW
col_of() {
	local row="$1" text="$2" line prefix
	line="$(screen | sed -n "$((row + 1))p")"
	prefix="${line%%"$text"*}"
	[ "$prefix" != "$line" ] || return 1
	printf '%s' "${#prefix}"
}

export LC_ALL=C.UTF-8

# --- 1. summary renders, sampling is live ----------------------------------------------------------
wait_for "summary page '[ SUMMARY ]'" 30 on_screen '[ SUMMARY ]'
wait_for "status bar 'Native providers healthy'" 15 on_screen 'Native providers healthy'
wait_for "header 'OS Debian GNU/Linux'" 15 on_screen 'OS Debian GNU/Linux'
wait_for "status bar shows 'Generation N'" 15 generation
gen0="$(generation)"
wait_for "status-bar Generation increases past $gen0 (sampling is live)" 15 generation_above "$gen0"
wait_for "status-bar CPU % is a number > 0 (stress-ng running)" 20 cpu_positive
echo "   CPU $(status_cpu)%"

# --- 2. memory and top cpu -------------------------------------------------------------------------
mem_total() { local t; t="$(screen)" && grep -E 'Total +[0-9]+([.][0-9]+)? ?[KMGT]i?B' <<<"$t" | grep -qvE 'Total +0([.]0+)? ?[KMGT]i?B'; }
wait_for "memory panel shows a non-zero 'Total' size" 15 mem_total
top_cpu_stress() { local t; t="$(screen)" && sed -n '/\[ TOP CPU \]/,$p' <<<"$t" | grep -F stress-ng >/dev/null; }
wait_for "'[ TOP CPU ]' lists stress-ng" 20 top_cpu_stress
shot summary

# --- 3. performance page ---------------------------------------------------------------------------
key 2
wait_for "performance page '[ PERFORMANCE ]' after key 2" 15 on_screen '[ PERFORMANCE ]'
wait_for "performance page '% UTILIZATION'" 15 on_screen '% UTILIZATION'
wait_for "performance page '[ DETAILS ]'" 15 on_screen '[ DETAILS ]'
nproc_want="$(nproc)"
logical() { screen | grep -oE 'Logical processors +[0-9]+' | grep -oE '[0-9]+$'; }
logical_is() { [ "$(logical)" = "$1" ]; }
wait_for "'Logical processors' equals nproc ($nproc_want)" 15 logical_is "$nproc_want"

# --- 4. kitty graphics really drawn ----------------------------------------------------------------
win="$(kitty_win)"
[ -n "$win" ] || fail "no kitty X window found (xdotool search --class kitty)"
check "kitty window geometry and cell grid known" geometry "$win"
echo "   window ${WIN_WIDTH}x${WIN_HEIGHT}, grid ${COLS}x${LINES_}, cell ${CELL_W}x${CELL_H}"
txt="$(screen)"
printf '%s\n' "$txt" >"$OUT/performance-screen.txt"
mapfile -t scr <<<"$txt"
u_row='' d_row=''
for i in "${!scr[@]}"; do
	[ -z "$u_row" ] && [[ ${scr[i]} == *'[ % UTILIZATION ]'* ]] && u_row=$i
	[ -n "$u_row" ] && [ -z "$d_row" ] && [[ ${scr[i]} == *'[ DETAILS ]'* ]] && d_row=$i
done
[ -n "$u_row" ] && [ -n "$d_row" ] && [ $((d_row - u_row)) -gt 2 ] ||
	fail "expected graph rows between '[ % UTILIZATION ]' (row $u_row) and '[ DETAILS ]' (row $d_row)"
# the graph is the interior of the box titled '% UTILIZATION': between its ╭ and ╮ corners, and between
# its title row and the ╰ border just above '[ DETAILS ]' (0-based cells; bash substrings count characters)
uline="${scr[u_row]}"
pre="${uline%%╭\[ % UTILIZATION ]*}"
g_left=$((${#pre} + 1))
pre="${uline%╮*}"
g_right=$((${#pre} - 1))
g_top=$((u_row + 1)) g_bottom=$((d_row - 2))
[ "$g_right" -gt "$g_left" ] || fail "could not find the '% UTILIZATION' box corners on row $u_row"
rows_text=''
for ((i = u_row + 1; i < d_row; i++)); do
	rows_text+="${scr[i]:g_left:g_right - g_left + 1}"$'\n'
done
printf '%s' "$rows_text" >"$OUT/graph-text.txt"
if grep -q '[[:alnum:]]' <<<"$rows_text"; then
	fail "graph cells rows $g_top-$g_bottom, cols $g_left-$g_right hold text; expected only blanks / box drawing (see $OUT/graph-text.txt)"
fi
echo "ok: graph cell region (rows $g_top-$g_bottom, cols $g_left-$g_right) has no text"
crop_x=$((g_left * CELL_W)) crop_y=$((g_top * CELL_H))
crop_w=$(((g_right - g_left + 1) * CELL_W)) crop_h=$(((g_bottom - g_top + 1) * CELL_H))
lit_fraction() {
	shot performance
	import -window "$win" "$OUT/performance-window.png" 2>/dev/null || return 1
	convert "$OUT/performance-window.png" -crop "${crop_w}x${crop_h}+${crop_x}+${crop_y}" +repage "$OUT/graph-crop.png"
	LIT="$(convert "$OUT/graph-crop.png" -colorspace Gray -threshold 12% -format '%[fx:mean]' info:)"
	awk -v m="$LIT" 'BEGIN { exit !(m > 0.005) }'
}
wait_for "graph pixels ${crop_w}x${crop_h}+${crop_x}+${crop_y} lit (> 0.5%) by the Kitty graphics image" 15 lit_fraction
echo "   lit fraction $LIT (crop in $OUT/graph-crop.png)"

# --- 5. mouse click on the sidebar -----------------------------------------------------------------
p_row="$(row_of '3 Processes')"
[ -n "$p_row" ] || fail "expected the sidebar entry '3 Processes' on screen"
p_col="$(col_of "$p_row" 'Processes')" || fail "could not locate 'Processes' on line $((p_row + 1))"
click_x=$(((p_col + 3) * CELL_W + CELL_W / 2)) click_y=$((p_row * CELL_H + CELL_H / 2))
xdotool mousemove --window "$win" "$click_x" "$click_y" click 1
wait_for "processes page '[ PROCESSES ]' after clicking sidebar cell ($p_col,$p_row) at ${click_x},${click_y}" 15 \
	on_screen '[ PROCESSES ]'

# --- 6. the marker process is listed ---------------------------------------------------------------
marker_pid="$(pgrep -f "^$MARKER" | head -n 1)"
[ -n "$marker_pid" ] || fail "expected the marker process $MARKER to be running"
marker_row() { screen | grep -E "e2e-marker +$marker_pid +root( |$)"; }
wait_for "processes page lists 'e2e-marker' with PID $marker_pid and user root" 15 marker_row
shot processes

# --- 7. end the marker through the UI --------------------------------------------------------------
key /
wait_for "filter bar opens after '/'" 10 on_screen 'FILTER'
key e2e-marker
wait_for "filtered table still lists the e2e-marker row" 10 marker_row
K send-key enter
wait_for "filter bar closes on Enter" 10 not_on_screen '▏'
# a filter keeps a match's ancestors as context rows above it (tree view), so the single match is the last row
key G
key e
wait_for "confirmation '[ END 1 PROCESS? ]' after 'e'" 10 on_screen '[ END 1 PROCESS? ]'
wait_for "confirmation names e2e-marker (PID $marker_pid), not another row" 5 on_screen "e2e-marker (PID $marker_pid)"
shot confirm
key y
gone() { ! kill -0 "$marker_pid"; }
wait_for "marker PID $marker_pid is gone after confirming End task" 15 gone
wait_for "confirmation dialog closed" 10 not_on_screen 'END 1 PROCESS?'

# --- 8. resize ----------------------------------------------------------------------------------------
# openbox ignores a size request on a maximized window, so leave the maximized state first
K resize-os-window --action toggle-maximized
unmaximized() { geometry "$win" && [ "$WIN_WIDTH" -lt 1600 ]; }
wait_for "kitty window leaves the maximized state" 15 unmaximized
xdotool windowsize "$win" 900 600
# relaid out, not just clipped: the panel title row ends in its own top-right corner at the new width
relaid() {
	local t l
	t="$(screen)" || return 1
	l="$(grep -F '[ PROCESSES ]' <<<"$t" | head -n 1)"
	l="${l%"${l##*[! ]}"}"
	[[ $l == *╮ ]] && [ "${#l}" -le "$COLS" ]
}
small() { geometry "$win" && [ "$WIN_WIDTH" -le 900 ] && on_screen INSIDER && relaid && running; }
wait_for "insider redrawn for 900x600 ('INSIDER', panel fits the new width) and still running" 15 small
shot resized
K resize-os-window --action toggle-maximized
big() { geometry "$win" && [ "$WIN_WIDTH" -gt 900 ]; }
wait_for "kitty window maximized again" 15 big
key 1
wait_for "summary page renders again after restoring the size" 15 on_screen '[ SUMMARY ]'

# --- 9. settings ------------------------------------------------------------------------------------
key 4
wait_for "settings page '[ SETTINGS ]' after key 4" 15 on_screen '[ SETTINGS ]'
shot settings

# --- 10. quit ---------------------------------------------------------------------------------------
key q
wait_for "insider exits after 'q' (/tmp/insider.rc written)" 15 test -s /tmp/insider.rc
rc="$(tr -d '[:space:]' </tmp/insider.rc)"
[ "$rc" = 0 ] || fail "expected insider to exit 0, got $rc"
echo "ok: insider exited 0"
[ ! -s /tmp/insider.err ] || fail "expected empty insider stderr, got: $(head -c 2000 /tmp/insider.err)"
echo "ok: insider stderr empty"
echo "e2e: passed"
