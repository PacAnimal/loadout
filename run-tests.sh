#!/usr/bin/env bash
# loadout test runner — four lanes.
#
#   - mac   → on a Mac: cargo fmt --check, clippy -D warnings, cargo test, then the kitty/GUI parity, blur and
#             Settings click tests. On a Mac it runs natively. On any other host it runs on the Mac named by
#             $LOADOUT_MAC_TEST_HOST over ssh (see mac_remote below); unset is a clean skip, set but
#             unreachable is a FAILURE.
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
#   - hyprland → on an arm64 Mac (this one, or $LOADOUT_MAC_TEST_HOST as for mac): testing/vm/hyprland.sh boots an Ubuntu arm64 VM (QEMU + Hypervisor.framework,
#             virtio GPU as the KMS device Hyprland needs) and runs testing/linux/gui-e2e.sh hyprland there:
#             `loadout --gui` as a native Wayland client of Hyprland, driven by wtype, hyprctl, wlrctl, screenshots by
#             grim, all in
#             test-output/<UTC timestamp>-hyprland/. A clean skip on any other host or without
#             qemu-system-aarch64; a machine that cannot boot is a FAILURE.
#   - windows → on a real Windows box over ssh (PowerShell 7, MSVC Rust in C:\rust): the working tree is synced
#             to $LOADOUT_WINDOWS_TEST_PATH (default C:\tmp\loadout), then testing/windows/lane.ps1
#             runs clippy -D warnings, cargo test, cargo build -p loadout and `loadout.exe --dump` there.
#             The box keeps its own target/ and test-output/ between runs and nothing else of the old tree.
#             The host is $LOADOUT_WINDOWS_TEST_HOST, with no default: unset is a clean skip (you never
#             claimed the box), set but unreachable is a FAILURE (you did).
#             Then testing/windows/gui-smoke.ps1 opens loadout's window in the desktop session of
#             $LOADOUT_WINDOWS_TEST_DESKTOP_USER (a one-off Interactive scheduled task, since SYSTEM's ssh session
#             has no desktop), waits for redrawn frames showing PAGES, checks loadout's own canvas screenshot
#             (dump-sized, not blank), closes it and checks rc 0 and stderr.
#             That user has no default either; unset, or with no session on the box (`query user`), is a
#             FAILURE. The dump, stderr and canvas.png land in test-output/<UTC timestamp>-windows/.
#
# Every lane ends with a stated verdict line (── <name>: passed ── / FAILED / skipped). A lane whose log
# shows no `test result:` lines, or whose results add up to 0 passed, covered nothing and FAILS.
#
# The test hosts and users come from the environment or from run-tests.env (see run-tests.env.example).
#
# Usage:
#   ./run-tests.sh          # default: mac, linux, hyprland, then windows (each runs even if an earlier one fails)
#   ./run-tests.sh mac      # only the Mac run (here, or on $LOADOUT_MAC_TEST_HOST)
#   ./run-tests.sh linux    # only the container lane (unit tests + kitty and gui e2e on x11, sway, kwin, gnome)
#   ./run-tests.sh hyprland # only the Hyprland VM lane (gui e2e on Hyprland, arm64 Mac, here or remote)
#   ./run-tests.sh windows  # only the Windows box lane (sync, then clippy, tests, build, --dump, gui smoke there)
set -euo pipefail

cd "$(dirname "$0")"

# Local settings: run-tests.env beside this script (gitignored; run-tests.env.example shows the keys). Lines
# KEY=value, # comments; only LOADOUT_* keys, and only those the environment does not set already. The file is
# read, never run.
if [ -f run-tests.env ]; then
	while IFS= read -r line || [ -n "$line" ]; do
		case "$line" in '' | '#'*) continue ;; esac
		key="${line%%=*}" value="${line#*=}"
		case "$key" in
			LOADOUT_[A-Z0-9_]*) [ -n "${!key+x}" ] || export "$key=$value" ;;
			*) echo "run-tests.env: ignored line: $line" >&2 ;;
		esac
	done < run-tests.env
fi

# a lane that had nothing to run says so with its own code, so run_lane never calls a skip a pass.
# 97 collides with nothing a lane's tools return (cargo 0/1/101, docker 125-127, ssh 255, signals 128+n)
LANE_SKIPPED=97

WIN_HOST="${LOADOUT_WINDOWS_TEST_HOST:-}"
WIN_DIR="${LOADOUT_WINDOWS_TEST_PATH:-C:\\tmp\\loadout}"
# one spelling: backslashes, no trailing one (which would put the $WIN_DIR.sync.tgz archive inside the tree
# the sync empties)
normalise_win_dir() {
	local dir="${1//\//\\}"
	while [ "$dir" != "${dir%\\}" ]; do dir="${dir%\\}"; done
	printf '%s' "$dir"
}
WIN_DIR="$(normalise_win_dir "$WIN_DIR")"
# what PowerShell takes for a single quote: ' and ‘ ’ ‚ ‛ (U+2018–U+201B), as UTF-8 bytes so no locale changes
# them, matched and replaced as whole strings
PS_QUOTES=("'" $'\xe2\x80\x98' $'\xe2\x80\x99' $'\xe2\x80\x9a' $'\xe2\x80\x9b')
# left in $WIN_DIR by every sync; the next sync empties only a directory that holds it (see win_sync)
WIN_MARKER=.loadout-sync

# the sync empties $WIN_DIR, so it must be a dedicated directory at least two levels below a drive: C:\ would
# wipe the drive, C:\tmp everything else in tmp. Other spellings that reach a drive (UNC, \\?\, relative)
# are refused rather than resolved, and so is a . or .. component
win_dir_refusal() {
	local dir="$1"
	case "$dir" in
		[A-Za-z]:\\*) ;;
		*) echo "must be an absolute path on a drive (C:\\…)"; return ;;
	esac
	local rest="${dir#?:\\}" part n=0
	local q
	for q in "${PS_QUOTES[@]}"; do
		case "$rest" in
			*"$q"*) echo "must not contain a single quote"; return ;;
		esac
	done
	local parts
	mapfile -t parts < <(printf '%s\n' "${rest//\\/$'\n'}")
	for part in "${parts[@]}"; do
		# Windows drops a component's trailing dots and spaces (C:\tmp\... and C:\tmp\  are C:\tmp)
		case "$part" in
			'') echo "must not contain an empty component"; return ;;
			*. | *' ') echo "must not have a component ending in a dot or a space"; return ;;
			*[:*?\"\<\>\|]*) echo "must not contain any of : * ? \" < > |"; return ;;
		esac
		n=$((n + 1))
	done
	[ "$n" -ge 2 ] || echo "must be at least two directories below a drive"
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

MAC_HOST="${LOADOUT_MAC_TEST_HOST:-}"
MAC_DIR="${LOADOUT_MAC_TEST_PATH:-.cache/loadout-test}"   # on the Mac, under the ssh user's home

# mac_remote LANE — runs `./run-tests.sh LANE` on $MAC_HOST in a copy of this tree, and prints its log.
# The copy is $MAC_DIR/src: tracked and new files, never anything ignored. Its target/ and test-output/ stay
# between runs; everything else is replaced, so a file deleted here is gone there too.
# The mac lane captures windows with screencapture, which needs the Screen Recording permission. An ssh
# session does not have it, so the mac lane runs in a new kitty window on the Mac's desktop (kitty has the
# permission) and this side waits for its exit code. The hyprland lane needs no screen and runs over ssh.
mac_remote() {
	local lane="$1" ssh=(ssh -o BatchMode=yes -o ConnectTimeout=10 "$MAC_HOST")
	# shellcheck disable=SC2016 # expands on the Mac
	if ! "${ssh[@]}" 'test "$(uname -s)" = Darwin' 2>/dev/null; then
		echo "   LOADOUT_MAC_TEST_HOST names '$MAC_HOST', which is not reachable over ssh or is not a Mac." >&2
		return 1
	fi
	echo "   synced to $MAC_HOST:$MAC_DIR/src"
	git ls-files -z --cached --others --exclude-standard |
		while IFS= read -r -d '' f; do [ ! -e "$f" ] || printf '%s\0' "$f"; done |
		tar cf - --null -T - |
		"${ssh[@]}" "mkdir -p $MAC_DIR/src && cd $MAC_DIR/src &&
			find . -mindepth 1 -maxdepth 1 ! -name target ! -name test-output -exec rm -rf {} + &&
			tar xmf -" || return 1
	if [ "$lane" = hyprland ]; then
		# a login shell: Homebrew's PATH (cargo, qemu)
		"${ssh[@]}" "zsh -lc 'cd $MAC_DIR/src && ./run-tests.sh hyprland'"
		return
	fi
	local stamp rc
	stamp="$(date -u +%Y%m%dT%H%M%SZ)"
	"${ssh[@]}" "rm -f $MAC_DIR/$lane.rc && open -na /Applications/kitty.app --args zsh -lc \
		'cd ~/$MAC_DIR/src && ./run-tests.sh $lane > ~/$MAC_DIR/$lane.log 2>&1; echo \$? > ~/$MAC_DIR/$lane.rc'" ||
		return 1
	local deadline=$((SECONDS + 3600))
	until rc="$("${ssh[@]}" "cat $MAC_DIR/$lane.rc 2>/dev/null")" && [ -n "$rc" ]; do
		if [ "$SECONDS" -ge "$deadline" ]; then
			echo "   the $lane lane on $MAC_HOST did not finish in 60 min" >&2
			return 1
		fi
		sleep 10
	done
	"${ssh[@]}" "cat $MAC_DIR/$lane.log"
	# artifacts of this run (directories named <UTC stamp>-mac, from this run's stamp on) come back to test-output/
	local dirs
	dirs="$("${ssh[@]}" "ls $MAC_DIR/src/test-output 2>/dev/null" | awk -v s="$stamp" '/-mac$/ && $0 >= s' | tr '\n' ' ')"
	if [ -n "$dirs" ]; then
		mkdir -p test-output
		"${ssh[@]}" "cd $MAC_DIR/src/test-output && COPYFILE_DISABLE=1 tar cf - --no-xattrs $dirs" | tar xf - -C test-output &&
			echo "   artifacts: test-output/ ($dirs)"
	fi
	echo "   ran on $MAC_HOST in kitty (started $stamp)"
	return "$rc"
}

run_mac() {
	if [ "$(uname -s)" != Darwin ]; then
		if [ -z "$MAC_HOST" ]; then
			echo "── Mac checks: skipped (this host is $(uname -s), and no LOADOUT_MAC_TEST_HOST) ──"
			return "$LANE_SKIPPED"
		fi
		echo "── Mac checks on $MAC_HOST (fmt, clippy, test, kitty/gui parity, blur, settings clicks) ──"
		mac_remote mac
		return
	fi
	echo "── Mac-native checks (fmt, clippy, test, kitty/gui parity, blur, settings clicks) ──"
	cargo fmt --all --check || return 1
	cargo clippy --workspace --all-targets -- -D warnings || return 1
	# Metal presents nothing to a locked console, so tests/gui_smoke.rs may skip its GPU window runs then, but
	# only when told to here, where the skip is announced; read first, as grep -q under pipefail would SIGPIPE ioreg
	local root
	root="$(/usr/sbin/ioreg -n Root -d1)" || return 1
	if grep -qE '"CGSSessionScreenIsLocked" ?= ?Yes|"IOConsoleLocked" ?= ?Yes' <<<"$root"; then
		echo "   note: the screen is locked, so the GPU window smoke tests, the kitty/gui parity, the blur check and the settings clicks are skipped" \
			"(unlock to cover them)"
		LOADOUT_ALLOW_LOCKED_SKIP=1 cargo test --workspace
	else
		cargo test --workspace || return 1
		# kitty with the reference config against the GUI, as windows on this display (testing/mac/parity.sh)
		testing/mac/parity.sh || return 1
		# windowBlur over a known pattern, judged off the screen (testing/mac/blur.sh)
		testing/mac/blur.sh || return 1
		# the Settings page's step arrows, clicked for real (testing/mac/settings.sh)
		testing/mac/settings.sh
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
	if [ "$(uname -s)" != Darwin ] && [ -n "$MAC_HOST" ]; then
		echo "── Hyprland VM on $MAC_HOST ──"
		mac_remote hyprland
		return
	fi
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

# a PowerShell single-quoted literal of $1; PowerShell takes ‘ ’ ‚ ‛ for ' too, and each is escaped by doubling
ps_quote() {
	local v="$1" q
	for q in "${PS_QUOTES[@]}"; do v="${v//"$q"/"$q$q"}"; done
	printf "'%s'" "$v"
}

# runs PowerShell script $1 on the box (any further arguments go to ssh). Sent base64-encoded, so nothing in it
# passes through a shell's quoting; -OutputFormat Text stops pwsh answering redirected output in CLIXML, and the
# login shell hands the script's exit status back with `exit $LASTEXITCODE`
win_ps() {
	local script="$1" encoded
	shift
	encoded="$(printf '%s' "\$ErrorActionPreference = 'Stop'; Set-ExecutionPolicy -Scope Process Bypass -Force
$script" | iconv -t UTF-16LE | base64 | tr -d '\n')"
	win_ssh "pwsh -NoProfile -NonInteractive -OutputFormat Text -EncodedCommand $encoded; exit \$LASTEXITCODE" "$@"
}

# send what git would carry and replace the box's tree with it, keeping only target\ and test-output\
win_sync() {
	local archive size
	archive="$(mktemp)"
	# safe beside run_lane's RETURN trap: lanes run in the left-hand subshell of run_lane's pipeline
	# shellcheck disable=SC2064 # $archive must expand now, not when the trap fires
	trap "rm -f '$archive'" RETURN
	# tracked files that still exist plus new ones, never anything ignored (target, test-output, references).
	# COPYFILE_DISABLE stops macOS tar adding ._ AppleDouble files; --no-xattrs stops provenance xattrs
	# becoming pax headers the box's tar warns about once per file
	git ls-files -z --cached --others --exclude-standard |
		while IFS= read -r -d '' f; do [ ! -e "$f" ] || [ "$f" = "$WIN_MARKER" ] || printf '%s\0' "$f"; done |
		COPYFILE_DISABLE=1 tar czf "$archive" --no-xattrs --null -T - || return 1
	size="$(wc -c < "$archive" | tr -d ' ')"
	# the archive arrives on stdin into a file beside the tree, and its byte count is checked before anything
	# is deleted. The path's shape cannot tell a real directory (C:\Users\someone) from the lane's own, so the
	# wipe runs only in an empty directory or one holding the marker an earlier sync left. The marker is never
	# deleted and is touched again after extracting.
	# everything but target\ and test-output\ is deleted first, so a file deleted here is gone there too (cargo
	# would still build a stale module or test file). Nothing is renamed: Windows refuses to rename a tree while
	# Defender or an exiting process holds a file in it. -m: files land with the sync's time, so an edit that kept
	# an old mtime (checkout, stash pop) still looks newer than the box's last build
	win_ps "\$dir = $(ps_quote "$WIN_DIR"); \$archive = \"\$dir.sync.tgz\"; \$marker = $(ps_quote "$WIN_MARKER")
		New-Item -ItemType Directory -Force -Path \$dir | Out-Null
		\$in = [Console]::OpenStandardInput(); \$out = [IO.File]::Create(\$archive)
		try { \$in.CopyTo(\$out) } finally { \$out.Close() }
		try {
			\$got = (Get-Item -LiteralPath \$archive).Length
			if (\$got -ne $size) { [Console]::Error.WriteLine(\"sync: $size bytes sent, \$got arrived\"); exit 1 }
			\$items = @(Get-ChildItem -Force -LiteralPath \$dir)
			if (-not (Test-Path -LiteralPath (Join-Path \$dir \$marker)) -and \$items.Count -gt 0) {
				[Console]::Error.WriteLine(\"sync: refusing to empty \${dir}: it is not empty and has no \$marker,\")
				[Console]::Error.WriteLine('      so an earlier sync did not make it. Point LOADOUT_WINDOWS_TEST_PATH at a')
				[Console]::Error.WriteLine('      new or empty directory, or, if it is the lane''s own copy, create the marker:')
				[Console]::Error.WriteLine(\"      \$dir\\\$marker\")
				exit 1
			}
			\$items | Where-Object { \$_.Name -notin 'target', 'test-output', \$marker } | Remove-Item -Recurse -Force
			tar.exe xzmf \$archive -C \$dir
			if (\$LASTEXITCODE -ne 0) { exit \$LASTEXITCODE }
			(Get-Item -LiteralPath (Join-Path \$dir \$marker)).LastWriteTime = Get-Date
		} finally {
			Remove-Item -Force -LiteralPath \$archive -ErrorAction SilentlyContinue
		}" < "$archive"
}

# the checks that run in the ssh session (testing/windows/lane.ps1)
win_checks() {
	win_ps "& (Join-Path $(ps_quote "$WIN_DIR") 'testing\\windows\\lane.ps1'); exit \$LASTEXITCODE"
}

# loadout.exe in the desktop user's interactive session (testing/windows/gui-smoke.ps1), which the ssh session
# (SYSTEM, session 0, no desktop) cannot reach. The dump, stderr and canvas.png come back to this host whether
# or not it passed, since a failure is when they are wanted
# The GUI runs need the desktop user's session on the box's console, unlocked: only there does Windows draw
# blur (a Remote Desktop session has transparency effects off), and gui-smoke.ps1 moves it there with tscon,
# which a locked console refuses. With LOADOUT_WINDOWS_VIEWER (a remote desktop viewer whose connection named
# $LOADOUT_WINDOWS_VIEWER_NAME, default the host's name, is that desktop), the lane signs the session in
# through that viewer (unlocking it), stops the viewer so the session is left disconnected, and afterwards
# starts it again if it was running: a viewer left running reconnects within seconds and takes the session back.
WIN_TS="${LOADOUT_WINDOWS_VIEWER:-}"
WIN_TS_NAME="${LOADOUT_WINDOWS_VIEWER_NAME:-${WIN_HOST:-}}"
WIN_TS_RESTART=0
# win_session_is STATE — the desktop user's session on the box is STATE: rdp (connected over Remote Desktop) or
# disc (disconnected)
win_session_is() {
	local bare="${2##*\\}" line
	# query session exits 1 even when it lists the sessions
	line="$(win_ps 'query session 2>&1 | Out-String | Write-Output; exit 0' 2>/dev/null |
		grep -iE "[[:space:]]${bare}[[:space:]]")" || return 1
	case "$1" in
		rdp) grep -qiE '^[ >]*rdp-tcp#[0-9]+[[:space:]].*Active' <<<"$line" ;;
		disc) grep -qiE "^[ >]*${bare}[[:space:]]+[0-9]+[[:space:]]+Disc" <<<"$line" ;;
	esac
}
win_sign_in() {
	[ -n "$WIN_TS" ] || return 0
	local state
	state="$("$WIN_TS" list | awk -v n="$WIN_TS_NAME" '$1 == n { print $6 }')" || return 1
	if [ -z "$state" ]; then
		echo "   $WIN_TS has no connection named $WIN_TS_NAME (LOADOUT_WINDOWS_VIEWER_NAME)" >&2
		return 1
	fi
	[ "$state" = - ] || WIN_TS_RESTART=1
	"$WIN_TS" start "$WIN_TS_NAME" >/dev/null || return 1
	local deadline=$((SECONDS + 120))
	until win_session_is rdp "$1"; do
		[ "$SECONDS" -lt "$deadline" ] || { echo "   the viewer did not connect $1's session in 120 s" >&2; return 1; }
		sleep 2
	done
	"$WIN_TS" stop "$WIN_TS_NAME" >/dev/null || return 1
	deadline=$((SECONDS + 60))
	until win_session_is disc "$1"; do
		[ "$SECONDS" -lt "$deadline" ] || { echo "   $1's session did not disconnect in 60 s" >&2; return 1; }
		sleep 2
	done
	echo "   signed $1 in through the viewer ($WIN_TS_NAME), then stopped it: the session is disconnected, unlocked"
}
# the viewer as it was before the lane: running again, or stopped (also when signing in failed half way)
win_viewer_restore() {
	[ -n "$WIN_TS" ] || return 0
	if [ "$WIN_TS_RESTART" = 1 ]; then
		"$WIN_TS" start "$WIN_TS_NAME" >/dev/null && echo "   the viewer ($WIN_TS_NAME) started again"
	else
		"$WIN_TS" stop "$WIN_TS_NAME" >/dev/null 2>&1 || true
	fi
}

win_desktop_smoke() {
	local user="${LOADOUT_WINDOWS_TEST_DESKTOP_USER:-}" out rc=0
	if [ -z "$user" ]; then
		echo "   LOADOUT_WINDOWS_TEST_DESKTOP_USER is not set, so the GUI smoke test has no desktop session to" >&2
		echo "   open loadout's window in. Set it to the user logged in on $WIN_HOST (RDP, active or disconnected)." >&2
		return 1
	fi
	local smoke
	smoke="& (Join-Path $(ps_quote "$WIN_DIR") 'testing\\windows\\gui-smoke.ps1') $(ps_quote "$user"); exit \$LASTEXITCODE"
	if win_sign_in "$user"; then
		win_ps "$smoke" || rc=$?
	else
		rc=1
	fi
	win_viewer_restore
	out="test-output/$(date -u +%Y%m%dT%H%M%SZ)-windows"
	mkdir -p "$out" || return 1
	# the runs: the default one into $out/, each other one into $out/<run>/ (fallback, cpu, settings, blur0, blur5)
	local src dst
	for src in win-gui win-gui-fallback win-gui-cpu win-gui-settings win-gui-blur0 win-gui-blur5; do
		dst="$out"
		[ "$src" = win-gui ] || dst="$out/${src#win-gui-}"
		mkdir -p "$dst" || return 1
		# into a file first, so a dropped link fails here instead of half-extracting; missing files are skipped.
		# The box's tar writes to a file, which goes out as raw bytes (a native pipe through pwsh would not)
		if ! win_ps "\$dir = Join-Path $(ps_quote "$WIN_DIR") 'test-output\\$src'
			if (-not (Test-Path -LiteralPath \$dir)) { exit 0 }
			\$names = @('dump.txt', 'stderr.txt', 'rc.txt', 'canvas.png', 'canvas-ref.png', 'canvas-prev.png',
				'canvas-before.png', 'canvas-after.png', 'window.png', 'backdrop.png', 'window.txt', 'window-clip.txt', 'close.err',
				'window-active.png', 'canvas-active.png', 'clip-active.txt', 'window-inactive.png', 'canvas-inactive.png',
				'clip-inactive.txt',
				'agent.log') |
				Where-Object { Test-Path -LiteralPath (Join-Path \$dir \$_) }
			if (\$names.Count -eq 0) { exit 0 }
			\$tar = [IO.Path]::GetTempFileName()
			try {
				tar.exe cf \$tar -C \$dir @names
				if (\$LASTEXITCODE -ne 0) { exit \$LASTEXITCODE }
				\$bytes = [IO.File]::ReadAllBytes(\$tar)
				\$o = [Console]::OpenStandardOutput(); \$o.Write(\$bytes, 0, \$bytes.Length); \$o.Flush()
			} finally {
				Remove-Item -Force -LiteralPath \$tar -ErrorAction SilentlyContinue
			}" > "$dst/artifacts.tar"; then
			echo "   could not copy the GUI smoke artifacts of $src back to $dst" >&2
			return 1
		fi
		if [ -s "$dst/artifacts.tar" ] && ! tar xf "$dst/artifacts.tar" -C "$dst"; then
			echo "   could not unpack the GUI smoke artifacts of $src in $dst" >&2
			return 1
		fi
		rm -f "$dst/artifacts.tar"
	done
	echo "   gui smoke artifacts: $out/ (other runs in $out/<run>/)"
	return "$rc"
}

run_windows() {
	if [ -z "$WIN_HOST" ]; then
		echo "── Windows checks: skipped (no LOADOUT_WINDOWS_TEST_HOST) ─────────"
		echo "   clippy, the tests and loadout --dump on Windows need a real box; this run does not cover them." >&2
		printf '%s\n' '   Set LOADOUT_WINDOWS_TEST_HOST to an ssh host (PowerShell 7, Rust in C:\rust) to include them.' >&2
		return "$LANE_SKIPPED"
	fi
	local refusal
	refusal="$(win_dir_refusal "$WIN_DIR")"
	if [ -n "$refusal" ]; then
		echo "   LOADOUT_WINDOWS_TEST_PATH '$WIN_DIR' $refusal: the sync deletes all but target and test-output in it." >&2
		return 1
	fi
	# `exit 0` means the same to every shell the box's sshd may start
	if ! ssh -o BatchMode=yes -o ConnectTimeout=10 "$WIN_HOST" 'exit 0' 2>/dev/null; then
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
