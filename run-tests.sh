#!/usr/bin/env bash
# loadout test runner — four lanes.
#
#   - mac   → natively on this Mac: cargo fmt --check, clippy -D warnings, cargo test. On any other host
#             it is a clean skip, because that host never claimed to be a Mac.
#   - linux → inside the Debian image built from testing/linux (same cache volumes as testing/linux/cargo.sh):
#             clippy -D warnings, cargo test, cargo build -p loadout, then eight e2e sub-steps, each with its
#             own verdict line, all run even if one fails: kitty-<desktop> (testing/linux/e2e.sh: the TUI in kitty)
#             and gui-<desktop> (testing/linux/gui-e2e.sh: `loadout --gui`) on x11 (Xvfb+openbox) and on three
#             Wayland compositors nested on Xvfb with the app as a native Wayland client: sway, kwin, gnome;
#             after gui-sway, parity-sway (testing/linux/parity.sh: TUI in kitty with the reference config against
#             --gui, pixel by pixel, on `--demo=still`, at output scale 1 and 2; artifacts in parity/sway/scale<n>/).
#             A desktop that cannot start fails its sub-step. Screenshots and dumps land in
#             test-output/<UTC timestamp>-linux/<kitty|gui>/<x11|sway|kwin|gnome>/.
#             No docker is a FAILURE, not a skip: this lane is claimed by default.
#   - hyprland → on this (arm64) Mac: testing/vm/hyprland.sh boots an Ubuntu arm64 VM (QEMU + Hypervisor.framework,
#             virtio GPU as the KMS device Hyprland needs) and runs testing/linux/gui-e2e.sh hyprland there:
#             `loadout --gui` as a native Wayland client of Hyprland, driven by wtype, hyprctl, wlrctl, screenshots by
#             grim, all in
#             test-output/<UTC timestamp>-hyprland/. A clean skip on any other host or without
#             qemu-system-aarch64; a machine that cannot boot is a FAILURE.
#   - windows → on a real Windows box over ssh (cygwin bash, MSVC Rust in C:\rust): the working tree is synced
#             to $LOADOUT_WINDOWS_TEST_PATH (default /cygdrive/c/tmp/loadout), then testing/windows/lane.sh
#             runs clippy -D warnings, cargo test, cargo build -p loadout and `loadout.exe --dump` there.
#             The box keeps its own target/ and test-output/ between runs and nothing else of the old tree.
#             The host is $LOADOUT_WINDOWS_TEST_HOST, with no default: unset is a clean skip (you never
#             claimed the box), set but unreachable is a FAILURE (you did).
#             Then testing/windows/gui-smoke.sh opens loadout's window in the desktop session of
#             $LOADOUT_WINDOWS_TEST_DESKTOP_USER (a one-off Interactive scheduled task, since SYSTEM's ssh session
#             has no desktop), waits for redrawn frames showing PAGES, checks loadout's own canvas screenshot
#             (dump-sized, not blank), closes it and checks rc 0 and stderr.
#             That user has no default either; unset, or with no session on the box (`query user`), is a
#             FAILURE. The dump, stderr and canvas.png land in test-output/<UTC timestamp>-windows/.
#
# Every lane ends with a stated verdict line (── <name>: passed ── / FAILED / skipped). A lane whose log
# shows no `test result:` lines, or whose results add up to 0 passed, covered nothing and FAILS.
#
# Usage:
#   ./run-tests.sh          # default: mac, linux, hyprland, then windows (each runs even if an earlier one fails)
#   ./run-tests.sh mac      # only the Mac-native run
#   ./run-tests.sh linux    # only the container lane (unit tests + kitty and gui e2e on x11, sway, kwin, gnome)
#   ./run-tests.sh hyprland # only the Hyprland VM lane (gui e2e on Hyprland, arm64 Mac host)
#   ./run-tests.sh windows  # only the Windows box lane (sync, then clippy, tests, build, --dump, gui smoke there)
set -euo pipefail

cd "$(dirname "$0")"

# a lane that had nothing to run says so with its own code, so run_lane never calls a skip a pass.
# 97 collides with nothing a lane's tools return (cargo 0/1/101, docker 125-127, ssh 255, signals 128+n)
LANE_SKIPPED=97

WIN_HOST="${LOADOUT_WINDOWS_TEST_HOST:-}"
WIN_DIR="${LOADOUT_WINDOWS_TEST_PATH:-/cygdrive/c/tmp/loadout}"
# a trailing slash would put the $WIN_DIR.sync.tgz archive inside the tree the sync empties
normalise_win_dir() {
	local dir="$1"
	while [ "$dir" != "${dir%/}" ] && [ "$dir" != / ]; do dir="${dir%/}"; done
	printf '%s' "$dir"
}
WIN_DIR="$(normalise_win_dir "$WIN_DIR")"
# left in $WIN_DIR by every sync; the next sync empties only a directory that holds it (see win_sync)
WIN_MARKER=.loadout-sync

# the sync empties $WIN_DIR, so it must be a dedicated directory at least two levels below a drive's cygwin
# mount: /cygdrive/c would wipe C:, /cygdrive/c/tmp everything else in tmp. Other spellings cygwin may map
# onto a drive (/c, /proc/cygdrive, //host) are refused rather than resolved. A backslash is a separator to
# cygwin and would slip a .. past the component check; a quote would break out of the remote commands
win_dir_refusal() {
	local dir="$1"
	case "$dir" in
		/) echo "is the filesystem root"; return ;;
		//*) echo "must not start with //"; return ;;
		/*) ;;
		*) echo "must be an absolute path"; return ;;
	esac
	case "$dir" in
		*//*) echo "must not contain an empty component"; return ;;
		*\'*) echo "must not contain a single quote"; return ;;
		*\\*) echo "must not contain a backslash"; return ;;
	esac
	case "$dir/" in
		*/./*|*/../*) echo "must not contain . or .. components"; return ;;
		/cygdrive/[a-zA-Z]/*) ;;
		*) echo "must be under a drive's /cygdrive/<letter> mount"; return ;;
	esac
	local below="${dir#/cygdrive/?}"
	case "${below#/}" in
		*/*) ;;
		*) echo "must be at least two directories below a drive" ;;
	esac
}

run_lane() {
	local name="$1"; shift
	local log rc
	log="$(mktemp)"
	# shellcheck disable=SC2064 # $log must expand now, not when the trap fires
	trap "rm -f '$log'" RETURN
	# the lane's own exit code, not tee's; set +e so errexit cannot abort before it is read
	set +e
	"$@" 2>&1 | tee "$log"
	rc=${PIPESTATUS[0]}
	set -e

	if [ "$rc" -eq "$LANE_SKIPPED" ]; then
		echo "── $name: skipped ──"
		return 0
	fi
	if [ "$rc" -ne 0 ]; then
		echo "── $name: FAILED ──" >&2
		return 1
	fi
	if [ ! -r "$log" ]; then
		echo "── $name: FAILED — could not read the lane's own output, so its verdict cannot be trusted ──" >&2
		return 1
	fi
	local results passed
	results="$(grep -c 'test result:' "$log" || true)"
	passed="$(grep -oE 'test result: [A-Za-z]+\. [0-9]+ passed' "$log" | grep -oE '[0-9]+ passed' |
		awk '{ s += $1 } END { print s + 0 }')"
	if [ "${results:-0}" -eq 0 ] || [ "$passed" -eq 0 ]; then
		echo "── $name: FAILED — no tests ran, so this lane covered nothing ──" >&2
		return 1
	fi
	echo "── $name: passed ──"
}

run_mac() {
	if [ "$(uname -s)" != Darwin ]; then
		echo "── Mac-native checks: skipped (this host is $(uname -s), not macOS) ──"
		return "$LANE_SKIPPED"
	fi
	echo "── Mac-native checks (fmt, clippy, test, kitty/gui parity) ─────────"
	cargo fmt --all --check || return 1
	cargo clippy --workspace --all-targets -- -D warnings || return 1
	# Metal presents nothing to a locked console, so tests/gui_smoke.rs may skip its GPU window runs then, but
	# only when told to here, where the skip is announced; read first, as grep -q under pipefail would SIGPIPE ioreg
	local root
	root="$(/usr/sbin/ioreg -n Root -d1)" || return 1
	if grep -qE '"CGSSessionScreenIsLocked" ?= ?Yes|"IOConsoleLocked" ?= ?Yes' <<<"$root"; then
		echo "   note: the screen is locked, so the GPU window smoke tests and the kitty/gui parity are skipped (unlock to cover them)"
		LOADOUT_ALLOW_LOCKED_SKIP=1 cargo test --workspace
	else
		cargo test --workspace || return 1
		# kitty with the reference config against the GUI, as windows on this display (testing/mac/parity.sh)
		testing/mac/parity.sh
	fi
}

run_linux() {
	echo "── Linux container (clippy, test, build, kitty + gui e2e on x11, sway, kwin, gnome) ──"
	if ! command -v docker >/dev/null 2>&1; then
		echo "   docker is not installed, so the Linux lane cannot run; it is claimed by default and fails." >&2
		return 1
	fi
	local stamp out
	stamp="$(date -u +%Y%m%dT%H%M%SZ)"
	out="/src/test-output/$stamp-linux"
	# checked, because run_lane clears errexit: a failed build would otherwise test a stale image
	docker build -t loadout-linux testing/linux || return 1
	local rc=0
	docker run --rm -v "$PWD":/src -v loadout-cargo-registry:/root/.cargo/registry -v loadout-linux-target:/target \
		-e OUT="$out" loadout-linux bash -c '
			set -euo pipefail
			cargo clippy --workspace --all-targets -- -D warnings
			# Windows-only code, checked without the box
			cargo clippy --target x86_64-pc-windows-gnu --workspace --all-targets -- -D warnings
			cargo test --workspace
			cargo build -p loadout
			# the pixel compare tool of testing/linux/parity.sh
			cargo build -p loadout --example parity
			# each e2e is its own sub-step with its own verdict; all run, any failure fails the lane.
			# timeout: a hung desktop or app is a failure with a verdict, not a stuck lane
			e2e_rc=0
			for step in kitty:x11:e2e.sh kitty:sway:e2e.sh gui:x11:gui-e2e.sh gui:sway:gui-e2e.sh parity:sway:parity.sh \
				kitty:kwin:e2e.sh gui:kwin:gui-e2e.sh kitty:gnome:e2e.sh gui:gnome:gui-e2e.sh; do
				IFS=: read -r front desktop script <<<"$step"
				name="$front-$desktop"
				echo "── e2e $name (testing/linux/$script $desktop) ──"
				step_rc=0
				# artifacts in $OUT/<front end>/<desktop>/
				OUT="$OUT/$front" timeout -k 10 600 "testing/linux/$script" "$desktop" || step_rc=$?
				if [ "$step_rc" -eq 0 ]; then
					echo "   e2e $name: passed"
				else
					echo "   e2e $name: FAILED (exit $step_rc)" >&2
					e2e_rc=1
				fi
			done
			exit "$e2e_rc"
		' || rc=$?
	echo "   e2e artifacts: test-output/$stamp-linux/"
	return "$rc"
}

# the VM script exits 2 when it could not run (no image, no boot): a failure here, since the host can run it
run_hyprland() {
	if [ "$(uname -s)" != Darwin ] || [ "$(uname -m)" != arm64 ]; then
		echo "── Hyprland VM: skipped ($(uname -s) $(uname -m) is not an arm64 Mac: the aarch64 guest needs hvf) ──"
		return "$LANE_SKIPPED"
	fi
	if ! command -v qemu-system-aarch64 >/dev/null 2>&1; then
		echo "── Hyprland VM: skipped (no qemu-system-aarch64; brew install qemu) ──"
		return "$LANE_SKIPPED"
	fi
	echo "── Hyprland VM (Ubuntu arm64 under hvf: gui e2e on Hyprland) ──────"
	testing/vm/hyprland.sh
}

# ssh exits 255 for its own failures and passes the remote status through otherwise, so a 255 is the link to
# the box dropping, not anything the lane did there
win_ssh() {
	local rc=0
	# shellcheck disable=SC2029 # the remote commands are built here on purpose
	ssh "$WIN_HOST" "$@" || rc=$?
	if [ "$rc" -eq 255 ]; then
		echo "   The ssh link to $WIN_HOST dropped (ssh exit 255), so this lane has no verdict." >&2
		echo "   Check the box is reachable (not rebooting or asleep) and run the lane again." >&2
	fi
	return "$rc"
}

# send what git would carry and replace the box's tree with it, keeping only target/ and test-output/
win_sync() {
	local archive size remote_archive="$WIN_DIR.sync.tgz"
	archive="$(mktemp)"
	# safe beside run_lane's RETURN trap: lanes run in the left-hand subshell of run_lane's pipeline
	# shellcheck disable=SC2064 # $archive must expand now, not when the trap fires
	trap "rm -f '$archive'" RETURN
	# tracked files that still exist plus new ones, never anything ignored (target, test-output, references).
	# COPYFILE_DISABLE stops macOS tar adding ._ AppleDouble files; --no-xattrs stops provenance xattrs
	# becoming pax headers GNU tar warns about once per file
	git ls-files -z --cached --others --exclude-standard |
		while IFS= read -r -d '' f; do [ ! -e "$f" ] || [ "$f" = "$WIN_MARKER" ] || printf '%s\0' "$f"; done |
		COPYFILE_DISABLE=1 tar czf "$archive" --no-xattrs --null -T - || return 1
	size="$(wc -c < "$archive" | tr -d ' ')"
	win_ssh "mkdir -p '$WIN_DIR'" || return 1
	# sent as a file, not piped into tar: tar reading sshd's pipe can see it end early, so only cat reads it
	# and the byte count is checked before anything is deleted
	if ! win_ssh "cat > '$remote_archive'" < "$archive"; then
		# shellcheck disable=SC2029 # $remote_archive is meant to expand here
		ssh "$WIN_HOST" "rm -f '$remote_archive'" 2>/dev/null || true
		return 1
	fi
	# the path's shape cannot tell a real directory (C:\Users\someone) from the lane's own, so the wipe runs
	# only in an empty directory or one holding the marker an earlier sync left; checked in the same command
	# as the deletion, so nothing can change in between. The marker is never deleted and is touched again after
	# extracting.
	# everything but target/ and test-output/ is deleted first, so a file deleted here is gone there too
	# (cargo would still build a stale module or test file). Nothing is renamed: Windows refuses to rename a
	# tree while Defender or an exiting process holds a file in it. -m: files land with the sync's time, so an
	# edit that kept an old mtime (checkout, stash pop) still looks newer than the box's last build.
	# Empty dirs go per top-level dir: -delete implies -depth, under which -prune does nothing
	win_ssh "got=\$(wc -c < '$remote_archive') && [ \"\$got\" -eq $size ] \\
		|| { echo \"sync: $size bytes sent, \$got arrived\" >&2; rm -f '$remote_archive'; exit 1; }
		cd '$WIN_DIR' || { rm -f '$remote_archive'; exit 1; }
		if [ ! -f '$WIN_MARKER' ] && [ -n \"\$(ls -A .)\" ]; then
			echo \"sync: refusing to empty $WIN_DIR: it is not empty and has no $WIN_MARKER, so it is not a directory\" >&2
			echo \"      an earlier sync made. Point LOADOUT_WINDOWS_TEST_PATH at a new or empty directory, or, if this\" >&2
			echo \"      really is the lane's own copy, create $WIN_DIR/$WIN_MARKER on the box once.\" >&2
			rm -f '$remote_archive'; exit 1
		fi
		find . -mindepth 1 \\( -path ./target -o -path ./test-output -o -path './$WIN_MARKER' \\) -prune -o ! -type d -print0 | xargs -0 rm -f \\
			&& find . -mindepth 1 -maxdepth 1 -type d ! -name target ! -name test-output -exec find {} -type d -empty -delete \\; \\
			&& tar xzmf '$remote_archive' -C '$WIN_DIR' && touch '$WIN_MARKER'; rc=\$?; rm -f '$remote_archive'
		exit \$rc"
}

# the checks that run in the ssh session (testing/windows/lane.sh). TERM: /etc/bash.bash_logout runs
# `clear`, which fails without one and would turn a green run's exit status red. PROFILEREAD (readonly as
# SYSTEM, so env -u rather than unset) makes cygwin's profile skip PATH setup and load a second cygwin1.dll
win_checks() {
	win_ssh "cd '$WIN_DIR' && TERM=\${TERM:-dumb} env -u PROFILEREAD -u ORIGINAL_PATH bash testing/windows/lane.sh"
}

# loadout.exe in the desktop user's interactive session (testing/windows/gui-smoke.sh), which the ssh session
# (SYSTEM, session 0, no desktop) cannot reach. The dump, stderr and canvas.png come back to the Mac whether
# or not it passed, since a failure is when they are wanted
win_desktop_smoke() {
	local user="${LOADOUT_WINDOWS_TEST_DESKTOP_USER:-}" out rc=0
	if [ -z "$user" ]; then
		echo "   LOADOUT_WINDOWS_TEST_DESKTOP_USER is not set, so the GUI smoke test has no desktop session to" >&2
		echo "   open loadout's window in. Set it to the user logged in on $WIN_HOST (RDP, active or disconnected)." >&2
		return 1
	fi
	case "$user" in
		*\'*) echo "   LOADOUT_WINDOWS_TEST_DESKTOP_USER must not contain a single quote." >&2; return 1 ;;
	esac
	win_ssh "cd '$WIN_DIR' && TERM=\${TERM:-dumb} env -u PROFILEREAD -u ORIGINAL_PATH bash testing/windows/gui-smoke.sh '$user'" ||
		rc=$?
	out="test-output/$(date -u +%Y%m%dT%H%M%SZ)-windows"
	mkdir -p "$out" || return 1
	# both runs: the default one into $out/, the GPU-fallback one into $out/fallback/
	local src dst
	for src in win-gui win-gui-fallback; do
		dst="$out"
		[ "$src" = win-gui ] || dst="$out/fallback"
		mkdir -p "$dst" || return 1
		# into a file first, so a dropped link fails here instead of half-extracting; missing files are skipped
		if ! win_ssh "[ ! -d '$WIN_DIR/test-output/$src' ] || { cd '$WIN_DIR/test-output/$src' &&
			tar cf - --ignore-failed-read dump.txt stderr.txt rc.txt canvas.png canvas-ref.png canvas-prev.png canvas-before.png canvas-after.png window.png window.txt window-clip.txt close.err agent.log 2>/dev/null; }" \
			> "$dst/artifacts.tar"; then
			echo "   could not copy the GUI smoke artifacts of $src back to $dst" >&2
			return 1
		fi
		if [ -s "$dst/artifacts.tar" ] && ! tar xf "$dst/artifacts.tar" -C "$dst"; then
			echo "   could not unpack the GUI smoke artifacts of $src in $dst" >&2
			return 1
		fi
		rm -f "$dst/artifacts.tar"
	done
	echo "   gui smoke artifacts: $out/ (fallback run: $out/fallback/)"
	return "$rc"
}

run_windows() {
	if [ -z "$WIN_HOST" ]; then
		echo "── Windows checks: skipped (no LOADOUT_WINDOWS_TEST_HOST) ─────────"
		echo "   clippy, the tests and loadout --dump on Windows need a real box; this run does not cover them." >&2
		printf '%s\n' '   Set LOADOUT_WINDOWS_TEST_HOST to an ssh host (cygwin bash, Rust in C:\rust) to include them.' >&2
		return "$LANE_SKIPPED"
	fi
	local refusal
	refusal="$(win_dir_refusal "$WIN_DIR")"
	if [ -n "$refusal" ]; then
		echo "   LOADOUT_WINDOWS_TEST_PATH '$WIN_DIR' $refusal: the sync deletes all but target and test-output in it." >&2
		return 1
	fi
	if ! ssh -o BatchMode=yes -o ConnectTimeout=10 "$WIN_HOST" true 2>/dev/null; then
		echo "   LOADOUT_WINDOWS_TEST_HOST names '$WIN_HOST', which is not reachable over ssh." >&2
		echo "   Naming a box is a claim that it is there, so this is a failure and not a skip." >&2
		return 1
	fi
	echo "── Windows box (sync to $WIN_HOST:$WIN_DIR; clippy, test, build, --dump, gui smoke) ──"
	# each step checked, because run_lane clears errexit: a failed sync would otherwise test the old tree
	win_sync || return 1
	win_checks || return 1
	win_desktop_smoke
}

case "${1:-default}" in
	mac) run_lane mac run_mac ;;
	linux) run_lane linux run_linux ;;
	hyprland) run_lane hyprland run_hyprland ;;
	windows) run_lane windows run_windows ;;
	default)
		rc=0
		run_lane mac run_mac || rc=1
		run_lane linux run_linux || rc=1
		run_lane hyprland run_hyprland || rc=1
		run_lane windows run_windows || rc=1
		exit "$rc"
		;;
	*) echo "usage: $0 [mac|linux|hyprland|windows|default]" >&2; exit 2 ;;
esac
