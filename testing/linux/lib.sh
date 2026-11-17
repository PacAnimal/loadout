# shellcheck shell=bash
# shellcheck disable=SC2329 # the small predicates are run through wait_for/check, which shellcheck cannot see
# Shared pieces of the Linux e2e scripts (sourced, not run): polling with deadlines, failure reports,
# screenshots, screen-text helpers, and the two virtual desktops the front ends run on:
#   x11  — Xvfb + openbox; clients run as root with DISPLAY set and WAYLAND_DISPLAY unset
#   sway — sway nested on Xvfb (WLR_BACKENDS=x11, WLR_RENDERER=pixman, xwayland disabled) in its own
#          dbus session; it and its clients run as the ordinary user $SESSION_USER, the clients with
#          WAYLAND_DISPLAY set and DISPLAY unset, so nothing can fall back to X
# Both desktops are one ${SCREEN_W}x${SCREEN_H} Xvfb screen: input goes in with xdotool and screenshots come
# out with import on that X display (the nested sway window covers it).
#
# The caller sources this, runs `e2e_init <desktop>` and `trap e2e_cleanup EXIT`, defines `screen` (prints
# the app's current text rows) before using the screen helpers, and may define `on_fail` (extra report).
# Every wait polls the real condition with a deadline; nothing sleeps to synchronise with app state.

export LC_ALL=C.UTF-8

SCREEN_W=1600 SCREEN_H=1000
E2E_PIDS=()     # clients, stopped first
DESKTOP_PIDS=() # window manager / compositor, then Xvfb, stopped last
DESKTOP='' WORK='' OUT_D='' XDG_RT='' SWAYSOCK='' SWAY_OUTPUT='' SWAY_XWIN='' MARKER=''
SESSION_USER=root SESSION_ENV=()
VIEW_XID='' VIEW_X=0 VIEW_Y=0 VIEW_W=0 VIEW_H=0

fail() {
	echo "e2e: FAILED — $*" >&2
	if declare -F on_fail >/dev/null; then on_fail || true; fi
	shot failure || true
	echo "e2e: screenshot $OUT_D/failure.png, logs in $OUT_D/" >&2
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

shot() { [ -n "${DISPLAY:-}" ] && import -window root "$OUT_D/$1.png" 2>/dev/null || true; }

# e2e_init DESKTOP NAME — per-run work dir (short: it holds sockets) and artifact dir $OUT/$DESKTOP
e2e_init() {
	DESKTOP="$1"
	case "$DESKTOP" in
		x11 | sway) ;;
		*) echo "usage: $0 x11|sway" >&2; exit 2 ;;
	esac
	OUT_D="${OUT:-/src/test-output/e2e}/$DESKTOP"
	mkdir -p "$OUT_D"
	rm -f "$OUT_D"/failure*
	WORK="$(mktemp -d /tmp/e2e.XXXXXX)"
	chmod 755 "$WORK"
	# a timeout's SIGTERM must still run the caller's EXIT trap, which stops the desktop
	trap 'exit 143' TERM INT
	echo "e2e: $2 on desktop $DESKTOP, artifacts in $OUT_D"
}

# --- processes ----------------------------------------------------------------------------------------
# as_user COMMAND... — exec COMMAND as $SESSION_USER with an empty environment (setpriv execs, so the pid of
# a background as_user is COMMAND's own pid and `wait` returns its own exit status)
as_user() { setpriv --reuid="$SESSION_USER" --regid="$SESSION_USER" --init-groups -- env -i "$@"; }

# spawn OUT ERR COMMAND... — runs COMMAND in the background as the session user with the session environment
# (x11: root, DISPLAY, no WAYLAND_DISPLAY; sway: $SESSION_USER, WAYLAND_DISPLAY, no DISPLAY); pid in SPAWNED
spawn() {
	local out="$1" err="$2"; shift 2
	if [ "$DESKTOP" = sway ]; then
		# setpriv directly, not the as_user function: a backgrounded function is a subshell whose pid is not the app's
		setpriv --reuid="$SESSION_USER" --regid="$SESSION_USER" --init-groups -- env -i "${SESSION_ENV[@]}" "$@" \
			>"$out" 2>"$err" &
	else
		env -u WAYLAND_DISPLAY DISPLAY="$DISPLAY" "$@" >"$out" 2>"$err" &
	fi
	SPAWNED=$!
	E2E_PIDS+=("$SPAWNED")
}

# install_bin — a copy of $INSIDER_BIN in the work dir that the session user can run: $BIN
install_bin() {
	local src="${INSIDER_BIN:-/target/debug/insider}"
	[ -x "$src" ] || fail "no insider binary at $src (INSIDER_BIN)"
	BIN="$WORK/insider"
	cp "$src" "$BIN"
	chmod 755 "$BIN"
}

exited() { ! kill -0 "$1" 2>/dev/null; }

# start_marker — a copy of sleep named e2e-marker, owned by the session user so its front end may end it
start_marker() {
	MARKER="$WORK/e2e-marker"
	cp /bin/sleep "$MARKER"
	chmod 755 "$MARKER"
	spawn /dev/null "$WORK/marker.log" "$MARKER" 600
	marker_started() { MARKER_PID="$(pgrep -f "^$MARKER" | head -n 1)" && [ -n "$MARKER_PID" ]; }
	wait_for "marker process $MARKER runs as $SESSION_USER" 10 marker_started
}

# stop_pids PID... — SIGTERM, up to 10 s to exit, then SIGKILL
stop_pids() {
	local p deadline=$((SECONDS + 10))
	for p; do kill -TERM "$p" 2>/dev/null || true; done
	for p; do
		while kill -0 "$p" 2>/dev/null && [ "$SECONDS" -lt "$deadline" ]; do sleep 0.1; done
		kill -KILL "$p" 2>/dev/null || true
		wait "$p" 2>/dev/null || true
	done
}

stop_user() {
	local deadline=$((SECONDS + 10))
	pkill -TERM -u "$SESSION_USER" 2>/dev/null || true
	while pgrep -u "$SESSION_USER" >/dev/null && [ "$SECONDS" -lt "$deadline" ]; do sleep 0.1; done
	pkill -KILL -u "$SESSION_USER" 2>/dev/null || true
}

e2e_cleanup() {
	set +e
	stop_pids "${E2E_PIDS[@]}"
	[ -z "$MARKER" ] || pkill -f "^$MARKER" 2>/dev/null
	[ "$SESSION_USER" = root ] || stop_user
	local i
	for ((i = ${#DESKTOP_PIDS[@]} - 1; i >= 0; i--)); do stop_pids "${DESKTOP_PIDS[i]}"; done
	if [ -n "$WORK" ] && [ -d "$WORK" ]; then
		cp "$WORK"/*.log "$WORK"/*.err "$WORK"/*.dump "$WORK"/sway.conf "$OUT_D"/ 2>/dev/null
		rm -rf "$WORK"
	fi
	[ -z "$XDG_RT" ] || rm -rf "$XDG_RT"
}

# --- desktops -----------------------------------------------------------------------------------------
desktop_start() {
	# -displayfd: Xvfb picks a free display and writes its number once it accepts connections.
	# -ac: the sway session user must be able to connect
	Xvfb -displayfd 3 -screen 0 "${SCREEN_W}x${SCREEN_H}x24" -dpi 96 -nolisten tcp -ac \
		3>"$WORK/xdisplay" >"$WORK/xvfb.log" 2>&1 &
	DESKTOP_PIDS+=($!)
	wait_for "Xvfb reports its display number" 20 test -s "$WORK/xdisplay"
	DISPLAY=":$(head -n 1 "$WORK/xdisplay" | tr -d '[:space:]')"
	export DISPLAY
	wait_for "Xvfb answers on $DISPLAY" 20 xdpyinfo
	case "$DESKTOP" in
		x11) start_openbox ;;
		sway) start_sway ;;
	esac
}

start_openbox() {
	openbox >"$WORK/openbox.log" 2>&1 &
	DESKTOP_PIDS+=($!)
	wm_ready() { xprop -root _NET_SUPPORTING_WM_CHECK | grep -q 'window id'; }
	wait_for "openbox manages $DISPLAY" 20 wm_ready
}

S() { SWAYSOCK="$SWAYSOCK" swaymsg "$@"; }

start_sway() {
	SESSION_USER=e2e
	id -u "$SESSION_USER" >/dev/null 2>&1 || useradd -m -s /bin/bash "$SESSION_USER" ||
		fail "could not create the session user $SESSION_USER"
	local home
	home="$(getent passwd "$SESSION_USER" | cut -d: -f6)"
	chown "$SESSION_USER" "$WORK"
	XDG_RT="$(mktemp -d /tmp/xdg.XXXXXX)"
	chown "$SESSION_USER" "$XDG_RT"
	chmod 700 "$XDG_RT"
	cat >"$WORK/sway.conf" <<-'EOF'
		xwayland disable
		default_border none
		default_floating_border none
		hide_edge_borders both
		gaps inner 0
		focus_on_window_activation focus
		for_window [shell=".*"] focus
	EOF
	local base=(HOME="$home" USER="$SESSION_USER" LOGNAME="$SESSION_USER" PATH="/usr/local/bin:/usr/bin:/bin"
		XDG_RUNTIME_DIR="$XDG_RT" LIBGL_ALWAYS_SOFTWARE=1 LC_ALL=C.UTF-8)
	as_user "${base[@]}" DISPLAY="$DISPLAY" WLR_BACKENDS=x11 WLR_RENDERER=pixman \
		dbus-run-session -- sway -c "$WORK/sway.conf" >"$WORK/sway.log" 2>&1 &
	DESKTOP_PIDS+=($!)

	wayland_socket() {
		local s
		for s in "$XDG_RT"/wayland-[0-9]*; do
			[ -S "$s" ] && { WAYLAND_SOCK="${s##*/}"; return 0; }
		done
		return 1
	}
	wait_for "sway creates its Wayland socket in $XDG_RT" 30 wayland_socket
	ipc_socket() {
		local s
		for s in "$XDG_RT"/sway-ipc.*.sock; do
			[ -S "$s" ] && { SWAYSOCK="$s"; return 0; }
		done
		return 1
	}
	wait_for "sway creates its IPC socket" 20 ipc_socket
	wait_for "sway answers on IPC" 20 S -t get_version
	sway_output() { SWAY_OUTPUT="$(S -t get_outputs -r | jq -r '.[0].name // empty')" && [ -n "$SWAY_OUTPUT" ]; }
	wait_for "sway has an output" 20 sway_output
	sway_xwin() {
		SWAY_XWIN="$(xdotool search --name "$SWAY_OUTPUT" | head -n 1)"
		[ -n "$SWAY_XWIN" ] || SWAY_XWIN="$(xdotool search --onlyvisible --name '.*' | head -n 1)"
		[ -n "$SWAY_XWIN" ]
	}
	wait_for "sway's output window '$SWAY_OUTPUT' exists on $DISPLAY" 20 sway_xwin
	sway_output_size "$SCREEN_W" "$SCREEN_H"
	# no window manager on Xvfb: keys go to the X input focus, so give it to sway's window
	xdotool windowfocus "$SWAY_XWIN"
	focused() { [ "$(xdotool getwindowfocus)" = "$SWAY_XWIN" ]; }
	wait_for "sway's output window has the X input focus" 10 focused
	SESSION_ENV=("${base[@]}" WAYLAND_DISPLAY="$WAYLAND_SOCK")
	echo "   sway on $DISPLAY: output $SWAY_OUTPUT, WAYLAND_DISPLAY=$WAYLAND_SOCK, user $SESSION_USER"
}

# sway_output_size W H — set the nested output's mode (the X window follows) and wait until it took
sway_output_size() {
	local w="$1" h="$2"
	S -- output "$SWAY_OUTPUT" mode --custom "${w}x${h}" >/dev/null || fail "swaymsg output $SWAY_OUTPUT mode ${w}x${h}"
	output_is() {
		[ "$(S -t get_outputs -r | jq -r --arg o "$SWAY_OUTPUT" '.[] | select(.name == $o) |
			"\(.current_mode.width)x\(.current_mode.height)"')" = "$1" ]
	}
	wait_for "sway output $SWAY_OUTPUT is ${w}x${h}" 15 output_is "${w}x${h}"
}

# sway_view — the one client window: "<x> <y> <w> <h> <shell> <app_id> <pid> <focused>", content rectangle in
# output coordinates
sway_view() {
	S -t get_tree -r | jq -re '[.. | objects | select(has("shell") and (.pid // 0) > 0)] | first | select(.) |
		"\(.rect.x + .window_rect.x) \(.rect.y + .window_rect.y) \(.window_rect.width) \(.window_rect.height) " +
		"\(.shell) \(.app_id // "-") \(.pid) \(.focused)"'
}

# view_geometry — content rectangle of the app window in root (Xvfb) pixels: VIEW_X VIEW_Y VIEW_W VIEW_H.
# x11 needs VIEW_XID; sway reads the tree and adds the position of its output window
view_geometry() {
	local X='' Y='' WIDTH='' HEIGHT=''
	if [ "$DESKTOP" = sway ]; then
		local v ox oy rest
		v="$(sway_view)" || return 1
		read -r VIEW_X VIEW_Y VIEW_W VIEW_H rest <<<"$v"
		eval "$(xdotool getwindowgeometry --shell "$SWAY_XWIN" | grep -E '^(X|Y)=')"
		ox="$X" oy="$Y"
		[ -n "$ox" ] && [ -n "$oy" ] || return 1
		VIEW_X=$((VIEW_X + ox)) VIEW_Y=$((VIEW_Y + oy))
	else
		[ -n "$VIEW_XID" ] || return 1
		eval "$(xdotool getwindowgeometry --shell "$VIEW_XID" | grep -E '^(X|Y|WIDTH|HEIGHT)=')"
		[ -n "$WIDTH" ] && [ -n "$HEIGHT" ] || return 1
		VIEW_X="$X" VIEW_Y="$Y" VIEW_W="$WIDTH" VIEW_H="$HEIGHT"
	fi
	[ "$VIEW_W" -gt 0 ] && [ "$VIEW_H" -gt 0 ]
}

# view_click X Y — left click at view-relative pixel X,Y; the pointer first moves next to it, so the app
# sees motion to the target even if the pointer was already there
# view_hover X Y — move the pointer to view-relative pixel (X, Y) without clicking
view_hover() {
	view_geometry || fail "app window geometry unknown"
	if [ "$DESKTOP" = x11 ]; then
		xdotool mousemove --window "$VIEW_XID" "$(($1 + 1))" "$2" mousemove --window "$VIEW_XID" "$1" "$2"
	else
		local x=$((VIEW_X + $1)) y=$((VIEW_Y + $2))
		xdotool mousemove "$((x + 1))" "$y" mousemove "$x" "$y"
	fi
}

view_click() {
	view_geometry || fail "app window geometry unknown"
	if [ "$DESKTOP" = x11 ]; then
		xdotool mousemove --window "$VIEW_XID" "$(($1 + 1))" "$2" mousemove --window "$VIEW_XID" "$1" "$2" click 1
	else
		local x=$((VIEW_X + $1)) y=$((VIEW_Y + $2))
		xdotool mousemove "$((x + 1))" "$y" mousemove "$x" "$y" click 1
	fi
}

# sway_resize PID W H — float the app's window and give it a W x H content size
sway_resize() { S "[pid=$1] floating enable, resize set width $2 px height $3 px" >/dev/null; }
sway_unfloat() { S "[pid=$1] floating disable" >/dev/null; }
# sway_is_xdg PID — the window of PID is a native xdg_shell client (xwayland is disabled anyway)
sway_is_xdg() {
	S -t get_tree -r | jq -e --argjson p "$1" '[.. | objects | select(.pid? == $p and .shell? == "xdg_shell")] | length > 0'
}

# view_lit NAME X Y W H — screenshot NAME (plus NAME-window.png), crop the view-relative rectangle into
# graph-crop.png; LIT is its fraction of pixels brighter than 12% grey, which must exceed 0.5%
view_lit() {
	local name="$1" x="$2" y="$3" w="$4" h="$5"
	view_geometry || return 1
	shot "$name"
	if [ "$DESKTOP" = x11 ]; then
		import -window "$VIEW_XID" "$OUT_D/$name-window.png" 2>/dev/null || return 1
	else
		convert "$OUT_D/$name.png" -crop "${VIEW_W}x${VIEW_H}+${VIEW_X}+${VIEW_Y}" +repage "$OUT_D/$name-window.png" ||
			return 1
	fi
	convert "$OUT_D/$name-window.png" -crop "${w}x${h}+${x}+${y}" +repage "$OUT_D/graph-crop.png" || return 1
	LIT="$(convert "$OUT_D/graph-crop.png" -colorspace Gray -threshold 12% -format '%[fx:mean]' info:)" || return 1
	awk -v m="$LIT" 'BEGIN { exit !(m > 0.005) }'
}

# --- helpers over the app's screen text (caller defines `screen`) ---------------------------------------
on_screen() { local t; t="$(screen)" && grep -qF -- "$1" <<<"$t"; }
not_on_screen() { local t; t="$(screen)" && ! grep -qF -- "$1" <<<"$t"; }
# status-bar field value after LABEL, e.g. "Generation 42" → 42
generation() { screen | grep -oE 'Generation [0-9]+' | tail -n 1 | grep -oE '[0-9]+'; }
generation_above() { local g; g="$(generation)" && [ "$g" -gt "$1" ]; }
status_cpu() { screen | grep -F 'Generation' | grep -oE 'CPU +[0-9]+([.][0-9]+)? ?%' | grep -oE '[0-9]+([.][0-9]+)?'; }
cpu_positive() { local c; c="$(status_cpu)" && awk -v c="$c" 'BEGIN { exit !(c > 0) }'; }
mem_total() {
	local t
	t="$(screen)" && grep -E 'Total +[0-9]+([.][0-9]+)? ?[KMGT]i?B' <<<"$t" | grep -qvE 'Total +0([.]0+)? ?[KMGT]i?B'
}
top_cpu_stress() { local t; t="$(screen)" && sed -n '/\[ TOP CPU \]/,$p' <<<"$t" | grep -F stress-ng >/dev/null; }
logical() { screen | grep -oE 'Logical processors +[0-9]+' | grep -oE '[0-9]+$'; }
logical_is() { [ "$(logical)" = "$1" ]; }
marker_row() { screen | grep -E "e2e-marker +$MARKER_PID +$SESSION_USER( |$)"; }
# process-table rows: "<name> <pid> <user>"
process_rows() { screen | grep -cE "[[:alnum:]] +[0-9]+ +(root|$SESSION_USER)( |$)"; }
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

# common_summary — the Summary page renders and sampling is live (stress-ng must be running)
common_summary() {
	wait_for "summary page '[ SUMMARY ]'" 30 on_screen '[ SUMMARY ]'
	wait_for "status bar 'Native providers healthy'" 15 on_screen 'Native providers healthy'
	wait_for "header 'OS Debian GNU/Linux'" 15 on_screen 'OS Debian GNU/Linux'
	wait_for "status bar shows 'Generation N'" 15 generation
	local gen0
	gen0="$(generation)"
	wait_for "status-bar Generation increases past $gen0 (sampling is live)" 15 generation_above "$gen0"
	wait_for "status-bar CPU % is a number > 0 (stress-ng running)" 20 cpu_positive
	echo "   CPU $(status_cpu)%"
	wait_for "memory panel shows a non-zero 'Total' size" 15 mem_total
	wait_for "'[ TOP CPU ]' lists stress-ng" 20 top_cpu_stress
}

# graph_box — on the Performance page, the graph is the interior of the box titled '% UTILIZATION': between
# its ╭ and ╮ corners, and between its title row and the ╰ border just above '[ DETAILS ]' (0-based cells;
# bash substrings count characters). Sets G_LEFT G_RIGHT G_TOP G_BOTTOM; the cells must hold no text
graph_box() {
	local txt u_row='' d_row='' i uline pre rows_text=''
	local -a scr
	txt="$(screen)" || fail "no screen text"
	printf '%s\n' "$txt" >"$OUT_D/performance-screen.txt"
	mapfile -t scr <<<"$txt"
	for i in "${!scr[@]}"; do
		[ -z "$u_row" ] && [[ ${scr[i]} == *'[ % UTILIZATION ]'* ]] && u_row=$i
		[ -n "$u_row" ] && [ -z "$d_row" ] && [[ ${scr[i]} == *'[ DETAILS ]'* ]] && d_row=$i
	done
	[ -n "$u_row" ] && [ -n "$d_row" ] && [ $((d_row - u_row)) -gt 2 ] ||
		fail "expected graph rows between '[ % UTILIZATION ]' (row $u_row) and '[ DETAILS ]' (row $d_row)"
	uline="${scr[u_row]}"
	pre="${uline%%╭\[ % UTILIZATION ]*}"
	G_LEFT=$((${#pre} + 1))
	pre="${uline%╮*}"
	G_RIGHT=$((${#pre} - 1))
	G_TOP=$((u_row + 1)) G_BOTTOM=$((d_row - 2))
	[ "$G_RIGHT" -gt "$G_LEFT" ] || fail "could not find the '% UTILIZATION' box corners on row $u_row"
	for ((i = u_row + 1; i < d_row; i++)); do
		rows_text+="${scr[i]:G_LEFT:G_RIGHT - G_LEFT + 1}"$'\n'
	done
	printf '%s' "$rows_text" >"$OUT_D/graph-text.txt"
	if grep -q '[[:alnum:]]' <<<"$rows_text"; then
		fail "graph cells rows $G_TOP-$G_BOTTOM, cols $G_LEFT-$G_RIGHT hold text; expected only blanks / box drawing (see $OUT_D/graph-text.txt)"
	fi
	echo "ok: graph cell region (rows $G_TOP-$G_BOTTOM, cols $G_LEFT-$G_RIGHT) has no text"
}

# graph_lit NAME CELL_W CELL_H — the graph box's pixels are lit (cell sizes may be fractional)
graph_lit() {
	local x y w h
	read -r x y w h < <(awk -v l="$G_LEFT" -v r="$G_RIGHT" -v t="$G_TOP" -v b="$G_BOTTOM" -v cw="$2" -v ch="$3" \
		'BEGIN { x = int(l * cw + 0.5); y = int(t * ch + 0.5)
			printf "%d %d %d %d\n", x, y, int((r + 1) * cw) - x, int((b + 1) * ch) - y }')
	wait_for "graph pixels ${w}x${h}+${x}+${y} of the window lit (> 0.5%)" 15 view_lit "$1" "$x" "$y" "$w" "$h"
	echo "   lit fraction $LIT (crop in $OUT_D/graph-crop.png)"
}
