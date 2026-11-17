#!/usr/bin/env bash
# The Windows lane's steps, run ON the Windows box (cygwin bash, as SYSTEM) from the synced tree.
# run-tests.sh syncs the tree and starts this; it is not meant to be run from the Mac.
#   bash testing/windows/lane.sh
set -euo pipefail
cd "$(dirname "$0")/../.."

# an ssh session gets no login PATH, so the toolchain is named outright. C:\rust holds the MSVC toolchain;
# C:\tools\cargo is another project's GNU toolchain and must not be picked up
export RUSTUP_HOME='C:\rust\rustup'
export CARGO_HOME='C:\rust\cargo'
export PATH="/cygdrive/c/rust/cargo/bin:$PATH"

# rustup's proxies pick their role from their own file name. cygwin resolves a symlinked proxy to
# rustup.exe before starting it, so a symlinked cargo.exe runs as rustup; hard links keep the name
fix_proxies() {
	local bin=/cygdrive/c/rust/cargo/bin f
	if [ ! -x "$bin/rustup.exe" ] || [ -L "$bin/rustup.exe" ]; then
		echo "   $bin/rustup.exe is missing or itself a symlink, so the proxies cannot be repaired." >&2
		return 1
	fi
	for f in "$bin"/*.exe; do
		[ -L "$f" ] || continue
		echo "   $f is a symlink, so it would run as rustup; replacing it with a hard link to rustup.exe."
		rm -f "$f" && ln "$bin/rustup.exe" "$f" || return 1
	done
}

step_clippy() { cargo clippy --workspace --all-targets -- -D warnings; }
step_test() { cargo test --workspace; }
step_build() { cargo build -p insider; }
# the real binary on the real OS: a non-zero exit fails the lane
step_dump() { target/debug/insider.exe --dump; }

# in order; a step is a step_<name> function that fails by returning non-zero
steps=(clippy test build dump)

fix_proxies
cargo --version
for s in "${steps[@]}"; do
	echo "==> $s"
	"step_$s"
done
