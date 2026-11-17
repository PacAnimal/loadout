#!/usr/bin/env bash
# insider test runner — two lanes.
#
#   - mac   → natively on this Mac: cargo fmt --check, clippy -D warnings, cargo test. On any other host
#             it is a clean skip, because that host never claimed to be a Mac.
#   - linux → inside the Debian image built from testing/linux (same cache volumes as testing/linux/cargo.sh):
#             clippy -D warnings, cargo test, cargo build -p insider, then testing/linux/e2e.sh, which runs
#             the real binary in kitty on a virtual X desktop and drives it by keyboard and mouse.
#             Screenshots and screen dumps land in test-output/<UTC timestamp>-linux/.
#             No docker is a FAILURE, not a skip: this lane is claimed by default.
#
# Every lane ends with a stated verdict line (── <name>: passed ── / FAILED / skipped). A lane whose log
# shows no `test result:` lines, or whose results add up to 0 passed, covered nothing and FAILS.
#
# Usage:
#   ./run-tests.sh          # default: mac, then linux (both run even if the first fails)
#   ./run-tests.sh mac      # only the Mac-native run
#   ./run-tests.sh linux    # only the container lane (unit tests + kitty e2e)
set -euo pipefail

cd "$(dirname "$0")"

# a lane that had nothing to run says so with its own code, so run_lane never calls a skip a pass
LANE_SKIPPED=97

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
	echo "── Mac-native checks (fmt, clippy, test) ──────────────────────────"
	cargo fmt --all --check || return 1
	cargo clippy --workspace --all-targets -- -D warnings || return 1
	cargo test --workspace
}

run_linux() {
	echo "── Linux container (clippy, test, build, kitty e2e) ───────────────"
	if ! command -v docker >/dev/null 2>&1; then
		echo "   docker is not installed, so the Linux lane cannot run; it is claimed by default and fails." >&2
		return 1
	fi
	local stamp out
	stamp="$(date -u +%Y%m%dT%H%M%SZ)"
	out="/src/test-output/$stamp-linux"
	# checked, because run_lane clears errexit: a failed build would otherwise test a stale image
	docker build -t insider-linux testing/linux || return 1
	local rc=0
	docker run --rm -v "$PWD":/src -v insider-cargo-registry:/root/.cargo/registry -v insider-linux-target:/target \
		-e OUT="$out" insider-linux bash -c '
			set -euo pipefail
			cargo clippy --workspace --all-targets -- -D warnings
			cargo test --workspace
			cargo build -p insider
			testing/linux/e2e.sh
		' || rc=$?
	echo "   e2e artifacts: test-output/$stamp-linux/"
	return "$rc"
}

case "${1:-default}" in
	mac) run_lane mac run_mac ;;
	linux) run_lane linux run_linux ;;
	default)
		rc=0
		run_lane mac run_mac || rc=1
		run_lane linux run_linux || rc=1
		exit "$rc"
		;;
	*) echo "usage: $0 [mac|linux|default]" >&2; exit 2 ;;
esac
