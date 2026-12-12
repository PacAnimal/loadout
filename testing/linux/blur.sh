#!/usr/bin/env bash
# windowBlur on a Linux desktop, judged off the screen: `loadout --gui --demo=still --transparency 50` over the
# `pattern` example's bands, once with --blur 0 and once with --blur 5, as a Wayland client and, where the
# desktop runs Xwayland, as an X11 client too:
#   testing/linux/blur.sh kwin-drm  — KWin on the KMS device (testing/vm's machine), Wayland and X11 clients
#   testing/linux/blur.sh hyprland  — Hyprland on the KMS device, a Wayland client
# The dump's `blur:` line must say what the desktop offers a client (KWin's or the ext background effect
# protocol among its Wayland globals; KWin's blur property on the root window on X11), and examples/blurcheck.rs
# judges the two screen copies against loadout's own frames: blurred where it is offered, else unchanged and
# still translucent.
#   LOADOUT_BIN       binary to run (default /target/debug/loadout)
#   LOADOUT_EXAMPLES  where the pattern and blurcheck examples are (default /target/debug/examples)
#   OUT               artifacts go to $OUT/blur-<desktop>/ (default /src/test-output/e2e)
set -euo pipefail
# shellcheck source=testing/linux/lib.sh
. "$(dirname "$0")/lib.sh"

e2e_init "${1:-kwin-drm}" "blur check"
rmdir "$OUT_D" 2>/dev/null || true
OUT_D="$(dirname "$OUT_D")/blur-$DESKTOP"
mkdir -p "$OUT_D"
trap e2e_cleanup EXIT
desktop_start
install_bin
EX="${LOADOUT_EXAMPLES:-/target/debug/examples}"
for e in pattern blurcheck; do
	cp "$EX/$e" "$WORK/$e" || fail "no $e example at $EX/$e (LOADOUT_EXAMPLES)"
	chmod 755 "$WORK/$e"
done
"$WORK/blurcheck" self-check >"$OUT_D/self-check.txt" || fail "blurcheck self-check: $(cat "$OUT_D/self-check.txt")"

spawn "$WORK/pattern.out" "$WORK/pattern.err" "$WORK/pattern"
PATTERN_PID="$SPAWNED"
echo "   pattern pid $PATTERN_PID"
mapped() { VIEW_PID="$1" view_geometry; }
wait_for "the pattern window is mapped" 20 mapped "$PATTERN_PID"

# offered CLIENT — the desktop offers a CLIENT (wayland|x11) client blur
offered() {
	if [ "$1" = wayland ]; then
		blur_offered_wayland "$WORK/wayland-0.log"
	else
		kwin_x11_env
		blur_offered_x11 as_user "${KWIN_X11_ENV[@]}"
	fi
}

# run CLIENT BLUR — loadout at --blur BLUR as a CLIENT client over the pattern: $OUT_D/CLIENT-BLUR.png (the
# screen), -frame.png (its own frame) and FRAME_AT (where the frame sits on the screen, as blurcheck's @DX,DY)
run() {
	# loadout writes as the session user, into the work dir
	local client="$1" blur="$2" dump="$WORK/$1-$2.dump" frame="$WORK/$1-$2-frame.png" pid
	local app=(env LOADOUT_GUI_DUMP="$dump" LOADOUT_GUI_SHOT="$frame" "$BIN" --gui --demo=still --transparency 50
		--blur "$blur")
	rm -f "$dump" "$frame" "$frame.req"
	if [ "$client" = wayland ]; then
		spawn "$WORK/$client-$blur.out" "$WORK/$client-$blur.err" env WAYLAND_DEBUG=client "${app[@]}"
		mv_debug() { cp "$WORK/$client-$blur.err" "$WORK/wayland-$blur.log"; }
	else
		# setpriv itself in the background, not a function: $! must be loadout's pid
		kwin_x11_env
		setpriv --reuid="$SESSION_USER" --regid="$SESSION_USER" --init-groups -- env -i "${KWIN_X11_ENV[@]}" "${app[@]}" \
			>"$WORK/$client-$blur.out" 2>"$WORK/$client-$blur.err" &
		SPAWNED=$!
		E2E_PIDS+=("$SPAWNED")
		mv_debug() { :; }
	fi
	pid="$SPAWNED"
	header() { sed -n "s/^$1: //p" "$dump" 2>/dev/null | head -n 1; }
	wait_for "$client blur $blur: loadout presents a frame" 30 test -s "$dump"
	mv_debug
	local want=unavailable
	! offered "$client" || want="available, level $blur, shown $blur"
	# KWin here runs its blur effect (lib.sh turns it on): there, blur must be offered, never quietly unavailable
	[ "$DESKTOP" != kwin-drm ] || [ "$want" != unavailable ] ||
		fail "$client blur $blur: KWin offers this client no blur (its blur effect did not load?)"
	blur_is() { [ "$(header blur)" = "$want" ]; }
	wait_for "$client blur $blur: the dump says 'blur: $want'" 15 blur_is
	wait_for "$client blur $blur: loadout's window is mapped" 20 mapped "$pid"
	if [ "$DESKTOP" = hyprland ]; then
		# Hyprland tiles a new window beside the pattern: float it over the pattern instead
		if ! { H dispatch setfloating "pid:$pid" >/dev/null &&
			H dispatch resizewindowpixel exact 1280 800,"pid:$pid" >/dev/null &&
			H dispatch movewindowpixel exact 160 100,"pid:$pid" >/dev/null; }; then
			fail "could not float loadout on Hyprland"
		fi
		at() { mapped "$pid" && [ "$VIEW_X" = 160 ] && [ "$VIEW_Y" = 100 ] && [ "$VIEW_W" = 1280 ]; }
		wait_for "$client blur $blur: loadout floats over the pattern at 160,100" 15 at
	fi
	FRAME_AT="$((-VIEW_X)),$((-VIEW_Y))"
	touch "$frame.req"
	served() { [ -s "$frame" ] && [ ! -e "$frame.req" ]; }
	wait_for "$client blur $blur: LOADOUT_GUI_SHOT served" 15 served
	cp "$frame" "$OUT_D/"
	# the screen, once two copies in a row are alike (the compositor has drawn the effect)
	local last='' sum
	settled() {
		shot "$client-$blur"
		[ -s "$OUT_D/$client-$blur.png" ] || return 1
		sum="$(md5sum <"$OUT_D/$client-$blur.png")"
		[ "$sum" = "$last" ] && return 0
		last="$sum"
		false
	}
	wait_for "$client blur $blur: two screen copies in a row are the same" 30 settled
	kill -TERM "$pid"
	wait_for "$client blur $blur: loadout exits on SIGTERM" 15 exited "$pid"
	local rc=0
	wait "$pid" || rc=$?
	[ "$rc" = 0 ] || fail "$client blur $blur: expected loadout to exit 0 on SIGTERM, got $rc"
	local display=wayland
	[ "$client" = wayland ] || display=x11
	[ "$(grep -v '^\[' "$WORK/$client-$blur.err" | grep -v ' -> \| <- \|^ *$')" = "loadout: gui display $display" ] ||
		fail "$client blur $blur: stderr is not only 'loadout: gui display $display': $(head -c 1500 "$WORK/$client-$blur.err")"
}

clients=(wayland)
[ -z "${KWIN_XDISPLAY:-}" ] || clients+=(x11)
for client in "${clients[@]}"; do
	run "$client" 0
	sharp_at="$FRAME_AT"
	run "$client" 5
	# the same place over the bands both times, so the two copies see the same pattern
	[ "$sharp_at" = "$FRAME_AT" ] || fail "$client: loadout's window moved between the runs ($sharp_at, then $FRAME_AT)"
	expect=()
	offered "$client" || expect=(--unblurred)
	"$WORK/blurcheck" compare "$OUT_D/$client-0.png" "$OUT_D/$client-0-frame.png@$sharp_at" \
		"$OUT_D/$client-5.png" "$OUT_D/$client-5-frame.png@$FRAME_AT" "${expect[@]}" >"$OUT_D/$client-verdict.txt" 2>&1 ||
		fail "$client: blurcheck: $(cat "$OUT_D/$client-verdict.txt")"
	echo "ok: $client: $(cat "$OUT_D/$client-verdict.txt")"
done
echo "blur: passed"
