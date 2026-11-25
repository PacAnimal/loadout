# shellcheck shell=bash
# shellcheck disable=SC2329 # the small predicates are run through wait_for/check, which shellcheck cannot see
# Shared pieces of the Linux e2e scripts (sourced, not run): polling with deadlines, failure reports,
# screenshots, screen-text helpers, and the virtual desktops the front ends run on:
#   x11   — Xvfb + openbox; clients run as root with DISPLAY set and WAYLAND_DISPLAY unset
#   sway  — sway nested on Xvfb (WLR_BACKENDS=x11, WLR_RENDERER=pixman, xwayland disabled), scripted with swaymsg
#   kwin  — kwin_wayland --x11-display nested on Xvfb (no --xwayland), scripted with KWin scripts over D-Bus
#   gnome — gnome-shell --nested --wayland --no-x11 (mutter's dummy mode spec gives the size), with the system
#           bus and systemd-logind running; scripted with org.gnome.Shell.Eval, which needs --unsafe-mode
# On the Wayland desktops the compositor and its clients run as the ordinary user $SESSION_USER with a fresh
# home and a short private XDG_RUNTIME_DIR; the clients get WAYLAND_DISPLAY and no DISPLAY, and no Xwayland
# runs, so nothing can fall back to X.
# Every nested desktop is one ${SCREEN_W}x${SCREEN_H} Xvfb screen: input goes in with xdotool and screenshots
# come out with import on that X display (a nested compositor's window covers it).
#   hyprland — Hyprland on a real KMS device (the testing/vm machine), not nested: seatd holds the seat, input
#              is wtype (keyboard), hyprctl (pointer position, window size) and wlrctl (buttons, through
#              wlr-virtual-pointer), screenshots are grim, and pixel
#              fractions come from lit.py beside this file (testing/vm/lit.py, which testing/vm/hyprland.sh
#              copies in: that machine has no ImageMagick)
#
# The caller sources this, runs `e2e_init <desktop>` and `trap e2e_cleanup EXIT`, defines `screen` (prints
# the app's current text rows) before using the screen helpers, and may define `on_fail` (extra report).
# Every wait polls the real condition with a deadline; nothing sleeps to synchronise with app state.

export LC_ALL=C.UTF-8

LIB_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SCREEN_W=1600 SCREEN_H=1000
E2E_PIDS=()     # clients, stopped first
DESKTOP_PIDS=() # window manager / compositor, then Xvfb, stopped last
DESKTOP='' WORK='' OUT_D='' XDG_RT='' SWAYSOCK='' SWAY_OUTPUT='' NESTED_XWIN='' MARKER=''
WAYLAND_SOCK='' HYPR_SIG=''
SESSION_USER=root SESSION_ENV=()
VIEW_XID='' VIEW_X=0 VIEW_Y=0 VIEW_W=0 VIEW_H=0

# E2E_ERR — the script's own stderr, saved by e2e_init: fail reports there even when it is called inside a
# predicate whose output wait_for or check discards
E2E_ERR=2
fail() {
	{
		echo "e2e: FAILED — $*"
		if declare -F on_fail >/dev/null; then on_fail || true; fi
		shot failure || true
		echo "e2e: screenshot $OUT_D/failure.png, logs in $OUT_D/"
	} >&"$E2E_ERR" 2>&1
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

shot() {
	if [ "$DESKTOP" = hyprland ]; then
		[ -z "$HYPR_SIG" ] || U grim -t png - >"$OUT_D/$1.png" 2>/dev/null || true
	elif [ "$DESKTOP" = kwin-drm ]; then
		# the KMS scanout itself, as root: KWin offers no screenshot protocol a script can use without its plugin
		ffmpeg -loglevel error -device /dev/dri/card0 -f kmsgrab -i - -frames:v 1 -vf hwdownload,format=bgr0 -y \
			"$OUT_D/$1.png" 2>>"$WORK/kmsgrab.err" || true
	else
		[ -n "${DISPLAY:-}" ] && import -window root "$OUT_D/$1.png" 2>/dev/null || true
	fi
}

# e2e_init DESKTOP NAME — per-run work dir (short: it holds sockets) and artifact dir $OUT/$DESKTOP
e2e_init() {
	exec {E2E_ERR}>&2
	DESKTOP="$1"
	case "$DESKTOP" in
		x11 | sway | kwin | gnome | hyprland | kwin-drm) ;;
		*) echo "usage: $0 x11|sway|kwin|gnome|hyprland|kwin-drm" >&2; exit 2 ;;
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
# (x11: root, DISPLAY, no WAYLAND_DISPLAY; Wayland: $SESSION_USER, WAYLAND_DISPLAY, no DISPLAY); pid in SPAWNED
spawn() {
	local out="$1" err="$2"; shift 2
	if wayland; then
		# setpriv directly, not the as_user function: a backgrounded function is a subshell whose pid is not the app's
		setpriv --reuid="$SESSION_USER" --regid="$SESSION_USER" --init-groups -- env -i "${SESSION_ENV[@]}" "$@" \
			>"$out" 2>"$err" &
	else
		env -u WAYLAND_DISPLAY DISPLAY="$DISPLAY" "$@" >"$out" 2>"$err" &
	fi
	SPAWNED=$!
	E2E_PIDS+=("$SPAWNED")
}

# install_bin — a copy of $LOADOUT_BIN in the work dir that the session user can run: $BIN
install_bin() {
	local src="${LOADOUT_BIN:-/target/debug/loadout}"
	[ -x "$src" ] || fail "no loadout binary at $src (LOADOUT_BIN)"
	BIN="$WORK/loadout"
	cp "$src" "$BIN"
	chmod 755 "$BIN"
}

exited() { ! kill -0 "$1" 2>/dev/null; }

# start_marker — a process named e2e-marker, owned by the session user so its front end may end it.
# The app names a process after its executable's file name, so the executable itself must be called
# e2e-marker: a copy of the shell (a renamed multi-call coreutils such as uutils refuses to run, and a script
# would be listed under its interpreter's name). It blocks in the builtin `read` on a FIFO nobody writes,
# so it has no child that would outlive it
start_marker() {
	MARKER="$WORK/e2e-marker"
	cp "$(readlink -f /bin/sh)" "$MARKER"
	chmod 755 "$MARKER"
	mkfifo -m 666 "$WORK/marker.fifo"
	spawn /dev/null "$WORK/marker.log" "$MARKER" -c "exec 3<>'$WORK/marker.fifo'; read -r _ <&3"
	marker_started() { MARKER_PID="$(pgrep -x -u "$SESSION_USER" e2e-marker | head -n 1)" && [ -n "$MARKER_PID" ]; }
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
		cp "$WORK"/*.log "$WORK"/*.err "$WORK"/*.dump "$WORK"/*.conf "$OUT_D"/ 2>/dev/null
		rm -rf "$WORK"
	fi
	# Hyprland's own log lives in its instance dir
	if [ -n "$XDG_RT" ]; then
		cp "$XDG_RT"/hypr/*/hyprland.log "$OUT_D/hyprland-instance.log" 2>/dev/null
		rm -rf "$XDG_RT"
	fi
	# a copy made for this run only
	[ "$DESKTOP" != kwin ] || rm -f /usr/local/bin/kwin_wayland
}

# --- windowBlur: what a desktop offers a client --------------------------------------------------------
# blur_offered_wayland LOG — a client's WAYLAND_DEBUG log LOG shows the compositor blurring for it: KWin's blur
# manager among the globals, or the ext background effect manager announcing its blur capability (bit 1)
blur_offered_wayland() {
	grep -qE 'global\([0-9]+, "org_kde_kwin_blur_manager"' "$1" && return 0
	local caps
	caps="$(grep -oE 'ext_background_effect_manager_v1[@#][0-9]+\.capabilities\([0-9]+\)' "$1" | tail -n 1 |
		grep -oE '[0-9]+\)$' | tr -d ')')"
	[ -n "$caps" ] && [ $((caps & 1)) = 1 ]
}
# blur_offered_x11 [PREFIX...] — the X11 window manager blurs: KWin announces it as a property of that name on
# the root window; PREFIX runs xprop (as the client would connect)
blur_offered_x11() { "$@" xprop -root | grep -q '^_KDE_NET_WM_BLUR_BEHIND_REGION('; }

# --- desktops -----------------------------------------------------------------------------------------
wayland() { [ "$DESKTOP" != x11 ]; }

desktop_start() {
	local xvfb=(Xvfb -displayfd 3 -screen 0 "${SCREEN_W}x${SCREEN_H}x24" -dpi 96 -nolisten tcp -ac)
	! wayland || session_setup
	if [ "$DESKTOP" = hyprland ]; then
		start_hyprland
		echo "   hyprland on $HYPR_MON: WAYLAND_DISPLAY=$WAYLAND_SOCK, user $SESSION_USER, no Xwayland"
		return
	fi
	if [ "$DESKTOP" = kwin-drm ]; then
		start_kwin_drm
		echo "   kwin on the KMS device: WAYLAND_DISPLAY=$WAYLAND_SOCK, Xwayland $KWIN_XDISPLAY, user $SESSION_USER"
		return
	fi
	# -displayfd: Xvfb picks a free display and writes its number once it accepts connections.
	# -ac: the session user must be able to connect. kwin and gnome get an Xvfb of the session user's own:
	# Mesa in the nested compositor cannot attach MIT-SHM segments of a root Xvfb and draws nothing
	case "$DESKTOP" in
		kwin | gnome) as_user PATH=/usr/bin:/bin "${xvfb[@]}" 3>"$WORK/xdisplay" >"$WORK/xvfb.log" 2>&1 & ;;
		*) "${xvfb[@]}" 3>"$WORK/xdisplay" >"$WORK/xvfb.log" 2>&1 & ;;
	esac
	DESKTOP_PIDS+=($!)
	wait_for "Xvfb reports its display number" 20 test -s "$WORK/xdisplay"
	DISPLAY=":$(head -n 1 "$WORK/xdisplay" | tr -d '[:space:]')"
	export DISPLAY
	wait_for "Xvfb answers on $DISPLAY" 20 xdpyinfo
	case "$DESKTOP" in
		x11) start_openbox ;;
		sway) start_sway ;;
		kwin) start_kwin ;;
		gnome) start_gnome ;;
	esac
	if wayland; then
		echo "   $DESKTOP on $DISPLAY: WAYLAND_DISPLAY=$WAYLAND_SOCK, user $SESSION_USER, no Xwayland"
	fi
}

# session_setup — the ordinary user the Wayland desktop runs as, with a fresh home and a short private
# XDG_RUNTIME_DIR (sockets live there: a socket path must stay under 108 bytes); SESSION_BASE is its environment
session_setup() {
	SESSION_USER=e2e
	id -u "$SESSION_USER" >/dev/null 2>&1 || useradd -M -s /bin/bash "$SESSION_USER" ||
		fail "could not create the session user $SESSION_USER"
	chown "$SESSION_USER" "$WORK"
	mkdir -p "$WORK/home"
	chown "$SESSION_USER" "$WORK/home"
	XDG_RT="$(mktemp -d /tmp/xdg.XXXXXX)"
	chown "$SESSION_USER" "$XDG_RT"
	chmod 700 "$XDG_RT"
	SESSION_BASE=(HOME="$WORK/home" USER="$SESSION_USER" LOGNAME="$SESSION_USER" PATH="/usr/local/bin:/usr/bin:/bin"
		XDG_RUNTIME_DIR="$XDG_RT" LC_ALL=C.UTF-8)
	# the nested desktops render in software; the ones on the KMS device must not be told to (see start_hyprland)
	case "$DESKTOP" in
		hyprland | kwin-drm) ;;
		*) SESSION_BASE+=(LIBGL_ALWAYS_SOFTWARE=1) ;;
	esac
}

# wait_socket NAME — the compositor's Wayland socket $XDG_RT/NAME (a glob picks the first wayland-N)
wait_socket() {
	wayland_socket() {
		local s
		for s in "$XDG_RT"/$1; do
			[ -S "$s" ] && { WAYLAND_SOCK="${s##*/}"; return 0; }
		done
		return 1
	}
	wait_for "$DESKTOP creates its Wayland socket $1 in $XDG_RT" 45 wayland_socket "$1"
}

# nested_xwin — the nested compositor's output window on Xvfb (the root's one mapped child); NESTED_XWIN.
# No window manager runs on Xvfb, so keys go to the X input focus: give it to that window
nested_xwin() {
	find_xwin() {
		local w
		NESTED_XWIN=''
		for w in $(xwininfo -root -children | awk '/^ +0x[0-9a-f]+ / { print $1 }'); do
			if xwininfo -id "$w" | grep -q 'Map State: IsViewable'; then NESTED_XWIN=$((w)); return 0; fi
		done
		return 1
	}
	wait_for "$DESKTOP's output window is mapped on $DISPLAY" 30 find_xwin
	xdotool windowfocus "$NESTED_XWIN"
	focused() { [ "$(xdotool getwindowfocus)" = "$NESTED_XWIN" ]; }
	wait_for "$DESKTOP's output window has the X input focus" 10 focused
}

# start_session_bus — a session bus of the session user at $XDG_RT/bus, for the compositor and its clients
start_session_bus() {
	as_user "${SESSION_BASE[@]}" dbus-daemon --session --address="unix:path=$XDG_RT/bus" --nofork --nopidfile \
		>"$WORK/session-bus.log" 2>&1 &
	DESKTOP_PIDS+=($!)
	SESSION_BASE+=(DBUS_SESSION_BUS_ADDRESS="unix:path=$XDG_RT/bus")
	wait_for "the session bus answers" 15 as_user "${SESSION_BASE[@]}" gdbus call --session \
		--dest org.freedesktop.DBus --object-path /org/freedesktop/DBus --method org.freedesktop.DBus.ListNames
}
# U COMMAND... — COMMAND as the session user in the session environment (foreground)
U() { as_user "${SESSION_ENV[@]}" "$@"; }

start_openbox() {
	openbox >"$WORK/openbox.log" 2>&1 &
	DESKTOP_PIDS+=($!)
	wm_ready() { xprop -root _NET_SUPPORTING_WM_CHECK | grep -q 'window id'; }
	wait_for "openbox manages $DISPLAY" 20 wm_ready
}

S() { SWAYSOCK="$SWAYSOCK" swaymsg "$@"; }

start_sway() {
	cat >"$WORK/sway.conf" <<-'EOF'
		xwayland disable
		default_border none
		default_floating_border none
		hide_edge_borders both
		gaps inner 0
		focus_on_window_activation focus
		for_window [shell=".*"] focus
	EOF
	local base=("${SESSION_BASE[@]}")
	as_user "${base[@]}" DISPLAY="$DISPLAY" WLR_BACKENDS=x11 WLR_RENDERER=pixman \
		dbus-run-session -- sway -c "$WORK/sway.conf" >"$WORK/sway.log" 2>&1 &
	DESKTOP_PIDS+=($!)

	wait_socket 'wayland-[0-9]*'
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
		NESTED_XWIN="$(xdotool search --name "$SWAY_OUTPUT" | head -n 1)"
		[ -n "$NESTED_XWIN" ] || NESTED_XWIN="$(xdotool search --onlyvisible --name '.*' | head -n 1)"
		[ -n "$NESTED_XWIN" ]
	}
	wait_for "sway's output window '$SWAY_OUTPUT' exists on $DISPLAY" 20 sway_xwin
	sway_output_size "$SCREEN_W" "$SCREEN_H"
	# no window manager on Xvfb: keys go to the X input focus, so give it to sway's window
	xdotool windowfocus "$NESTED_XWIN"
	focused() { [ "$(xdotool getwindowfocus)" = "$NESTED_XWIN" ]; }
	wait_for "sway's output window has the X input focus" 10 focused
	SESSION_ENV=("${base[@]}" WAYLAND_DISPLAY="$WAYLAND_SOCK")
	echo "   sway output $SWAY_OUTPUT"
}

# --- kwin: kwin_wayland nested on Xvfb, scripted with KWin scripts loaded over D-Bus ---------------------
start_kwin() {
	# a file capability (kwin_wayland's CAP_SYS_NICE) cannot be honoured in a container, so exec fails:
	# a plain copy, first in PATH, has none
	cp /usr/bin/kwin_wayland /usr/local/bin/kwin_wayland || fail "could not copy kwin_wayland to /usr/local/bin"
	start_session_bus
	# kwin_scripting=true: a script's print() lands in kwin.log, which is how kwin_eval reads results back.
	# No --xwayland: the clients can only be Wayland clients
	as_user "${SESSION_BASE[@]}" DISPLAY="$DISPLAY" QT_LOGGING_RULES="kwin_scripting=true" \
		kwin_wayland --x11-display "$DISPLAY" --width "$SCREEN_W" --height "$SCREEN_H" --socket wayland-e2e \
		--no-lockscreen --no-global-shortcuts --no-kactivities >"$WORK/kwin.log" 2>&1 &
	DESKTOP_PIDS+=($!)
	wait_socket wayland-e2e
	SESSION_ENV=("${SESSION_BASE[@]}" WAYLAND_DISPLAY="$WAYLAND_SOCK")
	kwin_ready() { U dbus-send --session --print-reply --dest=org.kde.KWin /Scripting org.freedesktop.DBus.Peer.Ping; }
	wait_for "KWin's scripting answers on the session bus" 30 kwin_ready
	nested_xwin
}

KWIN_N=0
# kwin_eval BODY — run BODY (the body of a JS function returning a string) as a KWin script; result in
# KWIN_OUT. Each call loads a script of its own name and waits for its tagged print() in kwin.log
kwin_eval() {
	KWIN_N=$((KWIN_N + 1))
	local tag="e2e-$BASHPID-$KWIN_N-$RANDOM" js="$WORK/kwin-$BASHPID-$KWIN_N.js" id
	printf 'print("%s: " + (function () { %s })());\n' "$tag" "$1" >"$js"
	chmod 644 "$js"
	id="$(U dbus-send --session --print-reply=literal --dest=org.kde.KWin /Scripting \
		org.kde.kwin.Scripting.loadScript string:"$js" string:"$tag" | awk '{ print $2 }')"
	[ -n "$id" ] && [ "$id" -ge 0 ] 2>/dev/null || return 1
	U dbus-send --session --print-reply --dest=org.kde.KWin "/Scripting/Script$id" org.kde.kwin.Script.run \
		>/dev/null || return 1
	printed() { grep -qF "$tag: " "$WORK/kwin.log"; }
	local deadline=$((SECONDS + 10))
	until printed; do
		[ "$SECONDS" -lt "$deadline" ] || break
		sleep 0.1
	done
	KWIN_OUT="$(grep -o "$tag: .*" "$WORK/kwin.log" | tail -n 1)"
	KWIN_OUT="${KWIN_OUT#"$tag: "}"
	U dbus-send --session --print-reply --dest=org.kde.KWin /Scripting org.kde.kwin.Scripting.unloadScript \
		string:"$tag" >/dev/null 2>&1
	printed
}

# --- gnome: gnome-shell --nested on Xvfb, scripted with org.gnome.Shell.Eval ------------------------------
start_system_bus() {
	# the system bus and logind, which GNOME Shell wants (one each per container; later runs reuse them)
	if ! gdbus call --system --dest org.freedesktop.DBus --object-path /org/freedesktop/DBus \
		--method org.freedesktop.DBus.ListNames >/dev/null 2>&1; then
		mkdir -p /run/dbus
		rm -f /run/dbus/pid
		dbus-daemon --system --fork >"$WORK/system-bus.log" 2>&1 || fail "the system bus did not start"
	fi
	if ! pgrep -x systemd-logind >/dev/null; then
		mkdir -p /run/systemd
		/usr/lib/systemd/systemd-logind >"$WORK/logind.log" 2>&1 &
	fi
	logind_ready() {
		gdbus call --system --dest org.freedesktop.login1 --object-path /org/freedesktop/login1 \
			--method org.freedesktop.DBus.Peer.Ping
	}
	wait_for "systemd-logind answers on the system bus" 20 logind_ready
}

start_gnome() {
	start_system_bus
	start_session_bus
	# banners ("Screen Lock disabled") would cover the app's pixels in screenshots
	as_user "${SESSION_BASE[@]}" gsettings set org.gnome.desktop.notifications show-banners false ||
		fail "could not turn GNOME's notification banners off"
	# --unsafe-mode: Eval answers (GNOME 41+ refuses it otherwise). --no-x11: no Xwayland.
	# The dummy mode spec is the nested output's size
	as_user "${SESSION_BASE[@]}" DISPLAY="$DISPLAY" XDG_SESSION_TYPE=wayland XDG_CURRENT_DESKTOP=GNOME \
		MUTTER_DEBUG_DUMMY_MODE_SPECS="${SCREEN_W}x${SCREEN_H}" \
		gnome-shell --nested --wayland --no-x11 --unsafe-mode --wayland-display wayland-e2e \
		>"$WORK/gnome-shell.log" 2>&1 &
	DESKTOP_PIDS+=($!)
	wait_socket wayland-e2e
	SESSION_ENV=("${SESSION_BASE[@]}" WAYLAND_DISPLAY="$WAYLAND_SOCK")
	started() { gnome_eval 'String(!Main.layoutManager._startingUp)' && [ "$GNOME_OUT" = true ]; }
	wait_for "GNOME Shell has started and answers Eval" 60 started
	nested_xwin
	# the shell starts in the overview, which would take the keys
	gnome_eval 'Main.overview.hide(); "ok"' || fail "could not leave GNOME's overview"
	no_overview() { gnome_eval 'String(Main.overview.visible)' && [ "$GNOME_OUT" = false ]; }
	wait_for "GNOME's overview is hidden" 15 no_overview
	# the nested mutter sends clients no pointer motion until it has seen a first button press; one click on the
	# empty desktop (no window is open yet) starts it
	xdotool mousemove "$((SCREEN_W - 100))" "$((SCREEN_H - 100))" click 1
	at_click() { gnome_eval 'global.get_pointer().slice(0, 2).join(" ")' && [ "$GNOME_OUT" = "$((SCREEN_W - 100)) $((SCREEN_H - 100))" ]; }
	wait_for "GNOME saw the pointer at the desktop click" 10 at_click
}

# gnome_eval JS — evaluate JS in the shell; its (JSON) result, unquoted when a string, in GNOME_OUT
gnome_eval() {
	local r
	r="$(U gdbus call --session --dest org.gnome.Shell --object-path /org/gnome/Shell \
		--method org.gnome.Shell.Eval "$1")" || return 1
	[[ $r == "(true, "* ]] || return 1
	r="${r#"(true, '"}"
	r="${r%"')"}"
	r="${r#\"}"
	GNOME_OUT="${r%\"}"
}

# --- hyprland: Hyprland on the machine's KMS device, as a login would start it ------------------------------
H() { U env HYPRLAND_INSTANCE_SIGNATURE="$HYPR_SIG" hyprctl "$@"; }

# start_seatd — seatd hands the session user the KMS device; mesa opens the DRM nodes itself beside it
start_seatd() {
	usermod -aG video,render,input "$SESSION_USER" ||
		fail "could not add $SESSION_USER to the video, render and input groups"
	seatd -g "$SESSION_USER" >"$WORK/seatd.log" 2>&1 &
	DESKTOP_PIDS+=($!)
	wait_for "seatd creates /run/seatd.sock" 15 test -S /run/seatd.sock
}

# --- kwin-drm: kwin_wayland on the KMS device (testing/vm's machine), with Xwayland --------------------------
start_kwin_drm() {
	start_seatd
	# KWin turns its blur effect on by default on hardware renderers only; here mesa renders in software
	mkdir -p "$WORK/home/.config"
	printf '[Plugins]\nblurEnabled=true\n' >"$WORK/home/.config/kwinrc"
	chown -R "$SESSION_USER" "$WORK/home/.config"
	start_session_bus
	# Xwayland's socket directory, which systemd-tmpfiles makes on an installed system
	install -d -m 1777 /tmp/.X11-unix
	as_user "${SESSION_BASE[@]}" LIBSEAT_BACKEND=seatd QT_LOGGING_RULES="kwin_scripting=true;kwin_xwl.debug=true" kwin_wayland --drm --xwayland --socket wayland-e2e --no-lockscreen \
		--no-global-shortcuts --no-kactivities >"$WORK/kwin.log" 2>&1 &
	DESKTOP_PIDS+=($!)
	wait_socket wayland-e2e
	SESSION_ENV=("${SESSION_BASE[@]}" WAYLAND_DISPLAY="$WAYLAND_SOCK")
	kwin_ready() { U dbus-send --session --print-reply --dest=org.kde.KWin /Scripting org.freedesktop.DBus.Peer.Ping; }
	wait_for "KWin's scripting answers on the session bus" 30 kwin_ready
	# Xwayland's display, for X11 clients: KWin listens on it and starts Xwayland for the first one
	xwayland() {
		local s
		for s in /tmp/.X11-unix/X*; do [ -S "$s" ] && KWIN_XDISPLAY=":${s##*/X}"; done
		[ -n "${KWIN_XDISPLAY:-}" ]
	}
	wait_for "KWin listens for X11 clients (Xwayland)" 20 xwayland
}
# kwin_x11_env — KWIN_X11_ENV, the environment of an X11 client of KWin's Xwayland: the session's without
# WAYLAND_DISPLAY, with KWin's cookie once it has made one
kwin_x11_env() {
	local a
	KWIN_X11_ENV=("${SESSION_BASE[@]}" DISPLAY="$KWIN_XDISPLAY")
	for a in "$XDG_RT"/xauth_*; do
		if [ -s "$a" ]; then KWIN_X11_ENV+=(XAUTHORITY="$a"); fi
	done
}

start_hyprland() {
	start_seatd
	cat >"$WORK/hyprland.conf" <<-'EOF'
		monitor = , preferred, 0x0, 1
		general {
		    border_size = 0
		    gaps_in = 0
		    gaps_out = 0
		}
		decoration {
		    rounding = 0
		    blur {
		        enabled = false
		    }
		    shadow {
		        enabled = false
		    }
		}
		animations {
		    enabled = false
		}
		misc {
		    disable_hyprland_logo = true
		    disable_splash_rendering = true
		    force_default_wallpaper = 0
		    background_color = 0x000000
		}
		xwayland {
		    enabled = false
		}
		ecosystem {
		    no_update_news = true
		    no_donation_nag = true
		}
	EOF
	chmod 644 "$WORK/hyprland.conf"
	# the virtio GPU has no 3D, so mesa renders in software through its KMS node on its own; forcing
	# LIBGL_ALWAYS_SOFTWARE hands Hyprland an EGL device with no DRM node, which it refuses
	as_user "${SESSION_BASE[@]}" LIBSEAT_BACKEND=seatd Hyprland -c "$WORK/hyprland.conf" >"$WORK/hyprland.log" 2>&1 &
	DESKTOP_PIDS+=($!)
	local hypr_pid=$!
	alive() { kill -0 "$hypr_pid" 2>/dev/null; }
	hypr_socket() {
		alive || fail "Hyprland exited (see $OUT_D/hyprland.log)"
		local s
		for s in "$XDG_RT"/hypr/*/.socket.sock; do
			[ -S "$s" ] && { HYPR_SIG="${s%/.socket.sock}"; HYPR_SIG="${HYPR_SIG##*/}"; return 0; }
		done
		return 1
	}
	wait_for "Hyprland creates its IPC socket in $XDG_RT/hypr" 60 hypr_socket
	wait_socket 'wayland-[0-9]*'
	SESSION_ENV=("${SESSION_BASE[@]}" WAYLAND_DISPLAY="$WAYLAND_SOCK")
	wait_for "Hyprland answers on IPC" 20 H version
	monitor() {
		local w h
		read -r HYPR_MON w h < <(H monitors -j | jq -re '.[0] | "\(.name) \(.width) \(.height)"')
		[ -n "$HYPR_MON" ] && [ "$w" -gt 0 ] || return 1
		HYPR_MON="$HYPR_MON ${w}x${h}"
	}
	wait_for "Hyprland drives a monitor" 20 monitor
	echo "   Hyprland $(H version -j | jq -r '.tag // .version // "?"')"
}

# hypr_view PID — VIEW_INFO for PID (Hyprland has server-side placement only, so frame = surface)
hypr_view() {
	local c x y w h xw mapped active
	c="$(H clients -j | jq -re --argjson p "$1" '[.[] | select(.pid == $p)] | first | select(.) |
		"\(.at[0]) \(.at[1]) \(.size[0]) \(.size[1]) \(.xwayland) \(.mapped)"')" || return 1
	read -r x y w h xw mapped <<<"$c"
	[ "$mapped" = true ] || return 1
	active="$(H activewindow -j | jq -r '.pid // empty')"
	local focused=false native=false
	[ "$active" != "$1" ] || focused=true
	[ "$xw" != false ] || native=true
	VIEW_INFO="$x $y $w $h $focused $native $x $y $w $h"
}

# compositor-side view of the app window of PID on kwin/gnome: VIEW_INFO="<x> <y> <w> <h> <focused> <wayland>",
# the content (buffer) rectangle in output coordinates
kwin_view() {
	kwin_eval "const w = workspace.windowList().find(w => w.pid === $1 && w.normalWindow); if (!w) return 'none';
		const b = w.bufferGeometry, f = w.frameGeometry; const r = v => Math.round(v);
		return [r(b.x), r(b.y), r(b.width), r(b.height), w.active,
		w.windowId === undefined || w.windowId === 0 || w.windowId === '', r(f.x), r(f.y), r(f.width), r(f.height)].join(' ');" ||
		return 1
	[ "$KWIN_OUT" != none ] && VIEW_INFO="$KWIN_OUT"
}
GNOME_WIN='global.get_window_actors().map(a => a.meta_window).find(w => w.get_pid() === PID)'
gnome_view() {
	gnome_eval "(() => { const w = ${GNOME_WIN//PID/$1}; if (!w) return 'none'; const b = w.get_buffer_rect(),
		f = w.get_frame_rect(); return [b.x, b.y, b.width, b.height, w.has_focus(), w.get_client_type() === 0,
		f.x, f.y, f.width, f.height].join(' '); })()" || return 1
	[ "$GNOME_OUT" != none ] && VIEW_INFO="$GNOME_OUT"
}

# VIEW_PID — the app whose window view_geometry and friends look at on kwin and gnome
VIEW_PID=''
# compositor_view PID — VIEW_INFO for PID on any Wayland desktop:
#   "<x> <y> <w> <h> <focused> <wayland> <frame x> <frame y> <frame w> <frame h>"
# the first rectangle is the client's own (main) surface, where the app's pixel (0, 0) is: KWin's and mutter's
# buffer rect (client-side decorations are subsurfaces around it), sway's window_rect; the second is the window
# frame with any decorations. Both in output coordinates
compositor_view() {
	case "$DESKTOP" in
		kwin | kwin-drm) kwin_view "$1" ;;
		gnome) gnome_view "$1" ;;
		hyprland) hypr_view "$1" ;;
		sway)
			local v x y w h shell pid focused
			v="$(sway_view)" || return 1
			read -r x y w h shell _ pid focused <<<"$v"
			[ "$pid" = "$1" ] || return 1
			VIEW_INFO="$x $y $w $h $focused $([ "$shell" = xdg_shell ] && echo true || echo false) $x $y $w $h"
			;;
		*) return 1 ;;
	esac
}
# view_focused PID — PID's window is the focused one (kwin/gnome: activate it if not)
view_focused() {
	compositor_view "$1" || return 1
	local f
	f="$(cut -d' ' -f5 <<<"$VIEW_INFO")"
	[ "$f" = true ] && return 0
	case "$DESKTOP" in
		kwin | kwin-drm) kwin_eval "const w = workspace.windowList().find(w => w.pid === $1 && w.normalWindow);
			if (w) workspace.activeWindow = w; return 'ok';" ;;
		gnome) gnome_eval "${GNOME_WIN//PID/$1}.activate(global.get_current_time()); 'ok'" ;;
		hyprland) H dispatch focuswindow "pid:$1" >/dev/null ;;
	esac
	return 1
}
# view_is_wayland PID — the compositor reports PID's window as a native Wayland (xdg_shell) client
view_is_wayland() { compositor_view "$1" && [ "$(cut -d' ' -f6 <<<"$VIEW_INFO")" = true ]; }

# view_resize PID W H — give PID's window a W x H content size (sway: floated), re-applied until the compositor
# reports it (the frame/content difference may only be known once the window is decorated)
view_resize() {
	# sway: one swaymsg command; the caller waits for the app to report the new size
	if [ "$DESKTOP" = sway ]; then sway_resize "$@"; return; fi
	resize_reached() {
		view_resize_once "$@" && compositor_view "$1" &&
			[ "$(cut -d' ' -f3,4 <<<"$VIEW_INFO")" = "$2 $3" ]
	}
	wait_for "$DESKTOP reports a $2x$3 content size for pid $1" 15 resize_reached "$@"
}
view_resize_once() {
	case "$DESKTOP" in
		sway) sway_resize "$1" "$2" "$3" ;;
		kwin | kwin-drm) kwin_eval "const w = workspace.windowList().find(w => w.pid === $1 && w.normalWindow); if (!w) return 'none';
			if (w.maximizeMode !== 0) w.setMaximize(false, false); const f = w.frameGeometry, b = w.bufferGeometry;
			w.frameGeometry = { x: 40, y: 40, width: $2 + f.width - b.width, height: $3 + f.height - b.height };
			return 'ok';" && [ "$KWIN_OUT" = ok ] ;;
		gnome) gnome_eval "(() => { const w = ${GNOME_WIN//PID/$1}; if (!w) return 'none'; w.unmaximize(3);
			const f = w.get_frame_rect(), b = w.get_buffer_rect();
			w.move_resize_frame(true, 40, 60, $2 + f.width - b.width, $3 + f.height - b.height); return 'ok'; })()" &&
			[ "$GNOME_OUT" = ok ] ;;
		hyprland)
			local floating
			floating="$(H clients -j | jq -r --argjson p "$1" '.[] | select(.pid == $p) | .floating')"
			if [ "$floating" != true ]; then
				H dispatch setfloating "pid:$1" >/dev/null || return 1
			fi
			H dispatch resizewindowpixel "exact $2 $3,pid:$1" >/dev/null ;;
	esac
}
# view_maximize PID — fill the output again (sway: tiled)
view_maximize() {
	case "$DESKTOP" in
		sway) sway_unfloat "$1" ;;
		kwin | kwin-drm) kwin_eval "const w = workspace.windowList().find(w => w.pid === $1 && w.normalWindow); if (!w) return 'none';
			w.setMaximize(true, true); return 'ok';" && [ "$KWIN_OUT" = ok ] ;;
		gnome) gnome_eval "(() => { const w = ${GNOME_WIN//PID/$1}; if (!w) return 'none'; w.maximize(3); return 'ok'; })()" &&
			[ "$GNOME_OUT" = ok ] ;;
		hyprland) H dispatch settiled "pid:$1" >/dev/null ;;
	esac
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
# x11 needs VIEW_XID; the Wayland desktops ask the compositor about VIEW_PID (sway: its one client) and add
# the position of the nested output window
view_geometry() {
	local X='' Y='' WIDTH='' HEIGHT=''
	if wayland; then
		local rest
		if [ "$DESKTOP" = sway ]; then
			local v
			v="$(sway_view)" || return 1
			read -r VIEW_X VIEW_Y VIEW_W VIEW_H rest <<<"$v"
		else
			compositor_view "$VIEW_PID" || return 1
			local fx fy
			read -r VIEW_X VIEW_Y VIEW_W VIEW_H _ _ fx fy _ <<<"$VIEW_INFO"
			# the client surface's offset into its frame: the decorations above and left of the grid
			VIEW_DX=$((VIEW_X - fx)) VIEW_DY=$((VIEW_Y - fy))
		fi
		# coordinates on the KMS device are the screen's; the nested ones are inside their X window
		case "$DESKTOP" in hyprland | kwin-drm) [ "$VIEW_W" -gt 0 ] && [ "$VIEW_H" -gt 0 ]; return ;; esac
		eval "$(xdotool getwindowgeometry --shell "$NESTED_XWIN" | grep -E '^(X|Y)=')"
		[ -n "$X" ] && [ -n "$Y" ] || return 1
		VIEW_X=$((VIEW_X + X)) VIEW_Y=$((VIEW_Y + Y))
	else
		[ -n "$VIEW_XID" ] || return 1
		eval "$(xdotool getwindowgeometry --shell "$VIEW_XID" | grep -E '^(X|Y|WIDTH|HEIGHT)=')"
		[ -n "$WIDTH" ] && [ -n "$HEIGHT" ] || return 1
		VIEW_X="$X" VIEW_Y="$Y" VIEW_W="$WIDTH" VIEW_H="$HEIGHT"
	fi
	[ "$VIEW_W" -gt 0 ] && [ "$VIEW_H" -gt 0 ]
}

# check_origin — the grid origin is the top-left of the client surface, not of the frame: print the frame's
# decoration offsets and require them to be plausible (0 ≤ offset < 80 px)
VIEW_DX=0 VIEW_DY=0
check_origin() {
	view_geometry || fail "app window geometry unknown"
	echo "   client surface ${VIEW_W}x${VIEW_H}+${VIEW_X}+${VIEW_Y} on the root, ${VIEW_DX},${VIEW_DY} px into its frame"
	[ "$VIEW_DX" -ge 0 ] && [ "$VIEW_DX" -lt 80 ] && [ "$VIEW_DY" -ge 0 ] && [ "$VIEW_DY" -lt 80 ] ||
		fail "implausible decoration offset ${VIEW_DX},${VIEW_DY} of the client surface in its frame"
	echo "ok: client surface origin is ${VIEW_DX},${VIEW_DY} px inside the frame (0 ≤ offset < 80)"
}

# view_click X Y — left click at view-relative pixel X,Y; the pointer first moves next to it, so the app
# sees motion to the target even if the pointer was already there
# view_hover X Y — move the pointer to view-relative pixel (X, Y) without clicking
view_hover() {
	view_geometry || fail "app window geometry unknown"
	if [ "$DESKTOP" = hyprland ]; then
		H dispatch movecursor "$((VIEW_X + $1 + 1))" "$((VIEW_Y + $2))" >/dev/null
		H dispatch movecursor "$((VIEW_X + $1))" "$((VIEW_Y + $2))" >/dev/null
	elif [ "$DESKTOP" = x11 ]; then
		xdotool mousemove --window "$VIEW_XID" "$(($1 + 1))" "$2" mousemove --window "$VIEW_XID" "$1" "$2"
	else
		local x=$((VIEW_X + $1)) y=$((VIEW_Y + $2))
		xdotool mousemove "$((x + 1))" "$y" mousemove "$x" "$y"
	fi
}

# type_keys TEXT — typed into the focused window; press_key KEYSYM — one named key (Return, Escape)
type_keys() {
	if [ "$DESKTOP" = hyprland ]; then U wtype -d 40 -- "$1"; else xdotool type --delay 40 -- "$1"; fi
}
press_key() {
	if [ "$DESKTOP" = hyprland ]; then U wtype -k "$1"; else xdotool key "$1"; fi
}
view_click() {
	view_geometry || fail "app window geometry unknown"
	if [ "$DESKTOP" = hyprland ]; then
		# hyprctl warps the pointer there without telling the client, so a virtual-pointer nudge sends it real
		# motion first; wlrctl then presses the button through wlr-virtual-pointer, as the session user
		view_hover "$1" "$2"
		if ! { U wlrctl pointer move 1 0 && U wlrctl pointer move -1 0 && U wlrctl pointer click left; }; then
			fail "wlrctl could not click on $DESKTOP"
		fi
	elif [ "$DESKTOP" = x11 ]; then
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
	if [ "$DESKTOP" = hyprland ]; then
		# no ImageMagick on that machine: grim crops, lit.py counts
		U grim -t ppm -g "$((VIEW_X + x)),$((VIEW_Y + y)) ${w}x${h}" - >"$OUT_D/graph-crop.ppm" || return 1
		LIT="$(python3 "$LIB_DIR/lit.py" "$OUT_D/graph-crop.ppm")" || return 1
		awk -v m="$LIT" 'BEGIN { exit !(m > 0.005) }'
		return
	elif [ "$DESKTOP" = x11 ]; then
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
	local os
	# shellcheck disable=SC1091 # the machine's own file
	os="$(. /etc/os-release && printf '%s' "${NAME:-Linux}")"
	wait_for "header 'OS $os' (this machine's /etc/os-release)" 15 on_screen "OS $os"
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
	wait_for "graph cell region holds no text, only blanks / box drawing (last scan in $OUT_D/graph-text.txt)" 15 graph_scan
	echo "   graph cells rows $G_TOP-$G_BOTTOM, cols $G_LEFT-$G_RIGHT"
}
# graph_scan — one look at the screen: sets G_*, writes the scan files, succeeds when the graph cells hold no text
graph_scan() {
	local txt u_row='' d_row='' i uline pre rows_text=''
	local -a scr
	txt="$(screen)" || return 1
	printf '%s\n' "$txt" >"$OUT_D/performance-screen.txt"
	mapfile -t scr <<<"$txt"
	for i in "${!scr[@]}"; do
		[ -z "$u_row" ] && [[ ${scr[i]} == *'[ % UTILIZATION ]'* ]] && u_row=$i
		[ -n "$u_row" ] && [ -z "$d_row" ] && [[ ${scr[i]} == *'[ DETAILS ]'* ]] && d_row=$i
	done
	# graph rows between '[ % UTILIZATION ]' and '[ DETAILS ]'
	[ -n "$u_row" ] && [ -n "$d_row" ] && [ $((d_row - u_row)) -gt 2 ] || return 1
	uline="${scr[u_row]}"
	pre="${uline%%╭\[ % UTILIZATION ]*}"
	G_LEFT=$((${#pre} + 1))
	pre="${uline%╮*}"
	G_RIGHT=$((${#pre} - 1))
	G_TOP=$((u_row + 1)) G_BOTTOM=$((d_row - 2))
	[ "$G_RIGHT" -gt "$G_LEFT" ] || return 1
	for ((i = u_row + 1; i < d_row; i++)); do
		rows_text+="${scr[i]:G_LEFT:G_RIGHT - G_LEFT + 1}"$'\n'
	done
	printf '%s' "$rows_text" >"$OUT_D/graph-text.txt"
	! grep -q '[[:alnum:]]' <<<"$rows_text"
}

# graph_lit NAME CELL_W CELL_H [GRID_X GRID_Y] — the graph box's pixels are lit (cell sizes may be fractional;
# the grid starts at GRID_X,GRID_Y, 0,0 by default)
graph_lit() {
	local x y w h
	read -r x y w h < <(awk -v l="$G_LEFT" -v r="$G_RIGHT" -v t="$G_TOP" -v b="$G_BOTTOM" -v cw="$2" -v ch="$3" \
		-v gx="${4:-0}" -v gy="${5:-0}" \
		'BEGIN { x = gx + int(l * cw + 0.5); y = gy + int(t * ch + 0.5)
			printf "%d %d %d %d\n", x, y, int((r + 1) * cw) - x, int((b + 1) * ch) - y }')
	wait_for "graph pixels ${w}x${h}+${x}+${y} of the window lit (> 0.5%)" 15 view_lit "$1" "$x" "$y" "$w" "$h"
	echo "   lit fraction $LIT (crop in $OUT_D/graph-crop.$([ "$DESKTOP" = hyprland ] && echo ppm || echo png))"
}
