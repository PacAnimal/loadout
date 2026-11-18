#!/usr/bin/env bash
# GUI smoke test of the built insider.exe, run ON the Windows box (cygwin bash, as SYSTEM) after lane.sh.
# SYSTEM's ssh session lives in session 0, which has no visible desktop, so insider runs in a session of the
# desktop user chosen on purpose: launch.ps1 picks their Active (connected) session if there is one, else
# their most recently disconnected one, and starts run.cmd there as that user (CreateProcessAsUser with their
# session token; no password needed). run.cmd starts insider.exe with a scratch APPDATA and the
# INSIDER_GUI_DUMP / INSIDER_GUI_SHOT seams, and agent.ps1 beside it captures and closes the window on
# request, since only that session can see its windows.
# Two runs: the default one (the GPU renderer), then one with INSIDER_GUI_FAIL_GPU_AFTER, where the GPU device is
# destroyed after a few frames and the same window must go on with the CPU painter (softbuffer).
# Everything lands in test-output/win-gui/ (the second run's files in test-output/win-gui-fallback/).
#   bash testing/windows/gui-smoke.sh <desktop user>
set -euo pipefail
cd "$(dirname "$0")/../.."

user="${1:-}"
base="$PWD/test-output/win-gui"

fail() { echo "   gui smoke: $*" >&2; exit 1; }
psh() { powershell.exe -NoProfile -NonInteractive -Command "\$ErrorActionPreference = 'Stop'; $1"; }

# the user name goes into PowerShell and icacls quoted; anything else could break out of the quotes
case "$user" in
	'') fail "no desktop user given" ;;
	*[!A-Za-z0-9._\ \\-]*) fail "desktop user '$user' has characters this script will not quote" ;;
esac
# `query user` names sessions by bare user name; its first column carries a '>' on the current session
bare="${user##*\\}"
sessions="$(query user 2>&1 || true)"
if ! printf '%s\n' "$sessions" | awk -v u="$bare" 'NR > 1 { sub(/^>/, "", $1); if (tolower($1) == tolower(u)) f = 1 } END { exit !f }'; then
	echo "$sessions" >&2
	fail "'$bare' has no session on this box (query user above), so there is no desktop to open the window on; log in (RDP) once and leave the session connected or disconnected"
fi

# only what this test started: the copied exe has a path no other insider has, and the agent is ours by
# its script path. Run on every exit; the processes are killed only if insider never reported its exit
cleanup() {
	local rc=$?
	[ -n "${dir:-}" ] || exit "$rc"
	if [ ! -e "$dir/rc.txt" ]; then
		# agent.ps1's tail tells what it last did (or why it is no longer there)
		if [ -s "$dir/agent.log" ]; then
			echo "   gui smoke: agent.log (last lines):" >&2
			tail -n 15 "$dir/agent.log" | tr -d '\r' | sed 's/^/     /' >&2
		fi
		touch "$dir/agent.stop" 2>/dev/null || true
		# the cmd.exe launch.ps1 started (pid ${launched:-none}), and insider and the agent by their paths
		# -1 when nothing was launched yet: no process has that id (0 is the System Idle Process)
		psh "Get-CimInstance Win32_Process | Where-Object { \$_.ProcessId -ne \$PID -and (\$_.ProcessId -eq ${launched:--1} -or \$_.ExecutablePath -ieq '$winexe' -or \$_.CommandLine -like '*$winagent*') } |
				ForEach-Object { Write-Host \"   gui smoke: killing leftover pid \$(\$_.ProcessId) (\$(\$_.Name))\"; Stop-Process -Id \$_.ProcessId -Force -ErrorAction SilentlyContinue }" || true
	fi
	exit "$rc"
}

# a leftover from an interrupted run would hold files open in either run's directory; it is ours by the
# same paths (and an older version's scheduled task by its name prefix)
for d in "$base" "$base-fallback"; do
	e="$(cygpath -w "$d/insider.exe")" a="$(cygpath -w "$d/agent.ps1")" c="$(cygpath -w "$d/run.cmd")"
	psh "Get-ScheduledTask -TaskName 'insider-gui-smoke-*' -ErrorAction SilentlyContinue | Unregister-ScheduledTask -Confirm:\$false
		Get-CimInstance Win32_Process | Where-Object { \$_.ProcessId -ne \$PID -and (\$_.ExecutablePath -ieq '$e' -or \$_.CommandLine -like '*$a*' -or \$_.CommandLine -like '*$c*') } |
		ForEach-Object { Stop-Process -Id \$_.ProcessId -Force -ErrorAction SilentlyContinue }" || fail "could not clear a previous run's processes"
done
# one run of insider.exe in the desktop session: $1 is gpu (the default renderer) or fallback (the GPU
# device destroyed after 3 frames); its files go to $dir
smoke() {
mode="$1"
case "$mode" in
	gpu) dir="$base" ;;
	*) dir="$base-fallback" ;;
esac
launched=''
winexe="$(cygpath -w "$dir/insider.exe")"
wincmd="$(cygpath -w "$dir/run.cmd")"
winagent="$(cygpath -w "$dir/agent.ps1")"
rm -rf "$dir" || fail "could not empty $dir (a previous run's process may still hold a file in it)"
mkdir -p "$dir" || fail "could not create $dir"
# a copy, so a window left open never locks target/debug/insider.exe against the next build
cp target/debug/insider.exe "$dir/" || fail "no target/debug/insider.exe to run"
cp testing/windows/agent.ps1 "$dir/" || fail "could not copy agent.ps1"
# cmd.exe misparses some LF-only scripts, so run.cmd goes up with CRLF
sed 's/\r*$/\r/' testing/windows/run.cmd > "$dir/run.cmd" || fail "could not write run.cmd"
[ "$mode" = gpu ] || printf '3\r\n' > "$dir/fail-gpu-after.txt" || fail "could not write fail-gpu-after.txt"
# cygwin creates files with ACLs from POSIX modes, which the desktop user may not be granted at all
icacls "$(cygpath -w "$dir")" /grant "${user}:(OI)(CI)M" /grant 'SYSTEM:(OI)(CI)F' /T /Q >/dev/null ||
	fail "could not grant $user access to $dir"

# in the session launch.ps1 chooses: the user's Active one, else their latest disconnected one
launch="$(powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$(cygpath -w "$PWD/testing/windows/launch.ps1")" \
	"$user" "cmd.exe /c \"$wincmd\"" "$(cygpath -w "$dir")" | tr -d '\r')" ||
	fail "could not start run.cmd in a session of $user: $launch"
session="$(sed -n 's/^session //p' <<<"$launch")"
launched="$(sed -n 's/^pid \([0-9][0-9]*\)$/\1/p' <<<"$launch")"
[ -n "$session" ] && [ -n "$launched" ] || fail "launch.ps1 did not report the session and pid: $launch"

# insider replaces dump.txt and canvas.png by renaming over them, which Windows refuses while a reader holds
# the file without delete sharing; cygwin's tools open with read, write and delete sharing, so these polls
# never block it (agent.ps1 and check-shot.ps1 open the same way explicitly)
frame() { { sed -n 's/^frame: \([0-9][0-9]*\)\r*$/\1/p' "$dir/dump.txt" 2>/dev/null || true; } | head -n 1; }
shows_pages() {
	grep -qx $'display: win32\r*' "$dir/dump.txt" 2>/dev/null || return 1
	grep -q PAGES "$dir/dump.txt" || return 1
	local n; n="$(frame)"
	[ -n "$n" ] && [ "$n" -ge 2 ]
}
later_frame() { local n; n="$(frame)"; [ -n "$n" ] && [ "$n" -gt "$first" ]; }
any() { local f; for f in "$@"; do [ ! -e "$dir/$f" ] || return 0; done; return 1; }
running() { [ ! -e "$dir/rc.txt" ] || fail "insider.exe exited (rc $(tr -d '\r\n ' < "$dir/rc.txt")) early; stderr: $(cat "$dir/stderr.txt" 2>/dev/null)"; }

# polls until "$@" succeeds; past $1 seconds it shows what it saw and fails. $2 names the wait. A deadline,
# not a sleep, is what bounds every wait; the 0.2s is only the polling interval
wait_for() {
	local secs="$1" what="$2"; shift 2
	local end=$((SECONDS + secs))
	until "$@"; do
		if [ "$SECONDS" -ge "$end" ]; then
			echo "   run.cmd was started as pid $launched in session $session" >&2
			[ ! -e "$dir/dump.txt" ] || { echo "   last dump:" >&2; cat "$dir/dump.txt" >&2; }
			fail "no $what within ${secs}s"
		fi
		sleep 0.2
	done
}
# the same, but an insider that has already exited ends the wait at once
up_and() { running; "$@"; }

echo "==> gui smoke $mode (as $user, run.cmd pid $launched)"
read -r sid sstate <<<"$session"
echo "   session $sid ($sstate)"
wait_for 90 "dump showing display win32, frame >= 2 and PAGES" up_and shows_pages
first="$(frame)"
wait_for 30 "frame after $first (the window stopped redrawing)" up_and later_frame
echo "   frames $first -> $(frame)"
renderer_line() { sed -n 's/^renderer: \(.*\)\r*$/\1/p' "$dir/dump.txt" 2>/dev/null | head -n 1 | tr -d '\r'; }
if [ "$mode" = gpu ]; then
	# graphics-accelerated: wgpu on the hardware adapter, or WARP in a session without one
	renderer="$(renderer_line)"
	case "$renderer" in
		gpu\ *) echo "   renderer: $renderer" ;;
		*) fail "dump says 'renderer: ${renderer:-<none>}', expected 'renderer: gpu …'" ;;
	esac
else
	# the device was destroyed after 3 frames: the dump reports the CPU painter, and it keeps presenting
	is_cpu() { [ "$(renderer_line)" = cpu ]; }
	wait_for 30 "dump switching to 'renderer: cpu' after the GPU device was destroyed" up_and is_cpu
	first="$(frame)"
	wait_for 30 "frame after $first on the CPU painter" up_and later_frame
	echo "   renderer: cpu (frames $first -> $(frame) after the GPU device was destroyed)"
fi

# evidence that pixels reached the window, not just text: insider writes its presented canvas on request
# (INSIDER_GUI_SHOT), which needs no visible desktop, unlike a screen copy in a disconnected RDP session
shot_done() { [ -e "$dir/canvas.png" ] && [ ! -e "$dir/canvas.png.req" ]; }
touch "$dir/canvas.png.req" || fail "could not request the canvas screenshot"
wait_for 30 "canvas.png written for canvas.png.req" up_and shot_done
# size: <cols>x<rows> <pxw>x<pxh> scale <f>
px="$(sed -n 's/^size: [0-9]*x[0-9]* \([0-9][0-9]*\)x\([0-9][0-9]*\) .*$/\1 \2/p' "$dir/dump.txt" | head -n 1)"
[ -n "$px" ] || fail "the dump has no 'size: <cols>x<rows> <w>x<h> scale <f>' line to check canvas.png against"
read -r pxw pxh <<< "$px"
powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$(cygpath -w "$PWD/testing/windows/check-shot.ps1")" \
	"$(cygpath -w "$dir/canvas.png")" "$pxw" "$pxh" || fail "canvas.png failed its check"

# the window as the desktop shows it, when it can be observed: a screen copy needs a connected (Active)
# session; in a disconnected one (the usual case) it is skipped, and said so
# a capture whose frames changed too little since the reference (compare-shot.ps1 exits 2) is taken again:
# on the box about one in four has too few changed blocks, so up to 6 times
for attempt in 1 2 3 4 5 6; do
rm -f "$dir/capture.ok" "$dir/capture.err" "$dir/window.txt" "$dir/window-clip.txt"
touch "$dir/capture.req" || fail "could not request the window capture"
wait_for 60 "capture answer from agent.ps1" up_and any capture.ok capture.err
[ ! -e "$dir/capture.err" ] || fail "could not capture the window: $(cat "$dir/capture.err")"
why="$(tr -d '\r' < "$dir/window.txt")"
case "$why" in captured\ *) ;; *) break ;; esac
echo "   window capture: $why"
# insider's own frames (a reference >= 5 s older, then three around the screen copy), compared with the
# screen over the clipped region: the screen must show what insider drew lately, not merely something
read -r cx cy cw ch < <(tr -d '\r' < "$dir/window-clip.txt") || fail "agent.ps1 wrote no window-clip.txt"
crc=0
cmp="$(powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File "$(cygpath -w "$PWD/testing/windows/compare-shot.ps1")" \
	"$(cygpath -w "$dir/window.png")" "$(cygpath -w "$dir/canvas-ref.png")" "$(cygpath -w "$dir/canvas-prev.png")" \
	"$(cygpath -w "$dir/canvas-before.png")" "$(cygpath -w "$dir/canvas-after.png")" \
	"$cx" "$cy" "$cw" "$ch" 2>&1 | tr -d '\r')" || crc=$?
[ "$crc" = 2 ] || break
echo "   capture $attempt: $cmp; capturing again"
done
case "$why" in
	captured\ *)
		[ "$crc" = 0 ] || fail "the window on screen does not match insider's frame: $cmp"
		echo "   window matches insider's frame: $cmp"
		printf '%s\r\nmatch: %s\r\n' "$why" "$cmp" > "$dir/window.txt"
		;;
	'session disconnected')
		# launch.ps1 chose this session as Active; a disconnect since then is the only way here
		[ "$sstate" = Disconnected ] || echo "   (session $sid was Active at launch and has since disconnected)"
		echo "   window capture skipped: $why"
		;;
	*) echo "   window capture skipped: $why" ;;
esac

up_and true
touch "$dir/close.req"
wait_for 30 "close answer from agent.ps1" any close.ok close.err
[ ! -e "$dir/close.err" ] || fail "could not close the window: $(cat "$dir/close.err")"
wait_for 30 "exit after the window was closed" any rc.txt
rc="$(tr -d '\r\n ' < "$dir/rc.txt")"
[ "$rc" = 0 ] || fail "insider.exe exited $rc after a graceful close; stderr: $(cat "$dir/stderr.txt")"
err="$(tr -d '\r' < "$dir/stderr.txt")"
if [ "$mode" = gpu ]; then
	[ "$err" = 'insider: gui display win32' ] || fail "stderr is not exactly the display line: $err"
	echo "   closed gracefully, rc 0, stderr is the display line"
else
	# the display line, then the one line reporting the switch
	if ! { [ "$(sed -n 1p <<<"$err")" = 'insider: gui display win32' ] && [ "$(wc -l <<<"$err")" -eq 2 ] &&
		sed -n 2p <<<"$err" | grep -q '^insider: gui renderer cpu (gpu device lost'; }; then
		fail "stderr is not the display line and one 'gui renderer cpu (gpu device lost …)' line: $err"
	fi
	echo "   closed gracefully, rc 0, stderr reports the switch to the CPU painter"
fi
}

trap cleanup EXIT
smoke gpu
smoke fallback
