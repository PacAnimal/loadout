#!/usr/bin/env bash
# The GUI e2e on Hyprland and the window blur check on Hyprland and on KWin, in a throwaway virtual machine on
# this Mac: both render only through a KMS device (KWin's blur needs its OpenGL compositing), which a container
# lacks.
#
#   testing/vm/hyprland.sh
#
# Boots Ubuntu's arm64 cloud image (26.04 LTS: Fedora stopped packaging Hyprland after 42) under QEMU with
# Hypervisor.framework, on a copy-on-write disk of its own, with a virtio GPU (a KMS device; Mesa renders in
# software), no display window and QEMU's user networking (ssh on a localhost port only). cloud-init makes a
# user with an ssh key made for this run; over ssh the loadout binary (built in testing/linux's arm64 image)
# goes in, testing/linux/gui-e2e.sh runs as root on its `hyprland` desktop (testing/linux/lib.sh), then
# testing/linux/blur.sh on `hyprland` and `kwin-drm`, each its own step with its own verdict, and the artifacts
# come back to test-output/<UTC>-hyprland/.
#
# The image is one release, named here with its sha256, so every run boots the same. The packages go into a
# second disk layer, built once from an apt snapshot of a fixed date and named by the package list, so a run
# installs nothing and needs no network beyond the cached state. Both stay in ${XDG_CACHE_HOME:-~/.cache}/loadout-vm;
# everything else (the run's disk, seed, key) is deleted and the machine killed when this exits.
# Needs qemu-system-aarch64, qemu-img, xorriso, docker, curl, shasum and ssh.
# LOADOUT_VM_TIMEOUT: seconds the guest e2e may run (600). Exit status: 0 passed, 1 failed, 2 could not run.
set -uo pipefail

src="$(cd "$(dirname "$0")/../.." && pwd)"
release=20261108
url=https://cloud-images.ubuntu.com/releases/26.04/release-$release/ubuntu-26.04-server-cloudimg-arm64.img
sha256=cf3b8472b84e7de37cdc2d2e9a9bf82b3edf0ab97113a1422eff048f26688e2f
# the archive as it was on the image's release day, so the package layer is the same whoever builds it
snapshot=${release}T000000Z
packages=(hyprland seatd grim wtype wlrctl jq stress-ng libgl1-mesa-dri libegl-mesa0 libgbm1 mesa-vulkan-drivers libvulkan1
	kwin-wayland xwayland x11-utils dbus-daemon ffmpeg)
cache="${XDG_CACHE_HOME:-$HOME/.cache}/loadout-vm"
stamp="$(date -u +%Y%m%dT%H%M%SZ)"
out="$src/test-output/$stamp-hyprland"

say() { printf 'vm: %s\n' "$*"; }
die() { say "$*" >&2; exit 2; }

[ "$(uname -s)" = Darwin ] || die "this runs on a Mac host (Hypervisor.framework); this is $(uname -s)"
for tool in qemu-system-aarch64 qemu-img xorriso docker curl shasum ssh ssh-keygen python3; do
	command -v "$tool" >/dev/null || die "no $tool"
done
qemu_bin="$(python3 -c 'import os, sys; print(os.path.realpath(sys.argv[1]))' "$(command -v qemu-system-aarch64)")"
firmware="$(dirname "$qemu_bin")/../share/qemu/edk2-aarch64-code.fd"
[ -r "$firmware" ] || die "no UEFI firmware at $firmware"

work="$(mktemp -d /tmp/loadout-vm.XXXXXX)"
QEMU_PID=''
# this run's own unfinished files in the shared cache (an image download, a package layer), never another run's
PARTIAL=()
cleanup() {
	if [ -n "$QEMU_PID" ]; then
		kill -TERM "$QEMU_PID" 2>/dev/null
		wait "$QEMU_PID" 2>/dev/null
	fi
	rm -rf "$work"
	[ "${#PARTIAL[@]}" -eq 0 ] || rm -f "${PARTIAL[@]}"
}
trap cleanup EXIT
trap 'exit 2' INT TERM HUP

# the image, checked against the sha256 above (a run fetching it at the same time writes a file of its own)
image="$cache/ubuntu-26.04-$release-arm64.img"
mkdir -p "$cache"
if [ ! -s "$image" ]; then
	say "fetching $url"
	part="$(mktemp "$cache/fetch.XXXXXX")" || die "could not make a download file in $cache"
	PARTIAL=("$part")
	curl -fsSL -o "$part" "$url" || die "could not fetch the image"
	# checked before it takes the image's name, so a bad download never becomes the cached image
	echo "$sha256  $part" | shasum -a 256 -c --status || die "the downloaded image's sha256 is not $sha256"
	mv "$part" "$image" || die "could not move the downloaded image to $image"
	PARTIAL=()
fi
echo "$sha256  $image" | shasum -a 256 -c --status ||
	die "$image is not the image named here (sha256 $sha256); delete it and run again to fetch it anew"
key_of_layer="$(printf '%s\n' "$sha256" "$snapshot" "${packages[@]}" | shasum -a 256 | cut -c1-16)"
layer="$cache/packages-$key_of_layer.qcow2"

# wait_for DESCRIPTION TIMEOUT_S COMMAND... — polls COMMAND every 0.5 s; the machine dying ends the wait
wait_for() {
	local what="$1" timeout="$2"; shift 2
	local deadline=$((SECONDS + timeout))
	until "$@" >/dev/null 2>&1; do
		if [ -n "$QEMU_PID" ] && ! kill -0 "$QEMU_PID" 2>/dev/null; then
			say "the machine stopped while waiting for: $what" >&2
			return 1
		fi
		[ "$SECONDS" -lt "$deadline" ] || { say "timed out after ${timeout}s waiting for: $what" >&2; return 1; }
		sleep 0.5
	done
}
console() {
	say "the machine's console, last lines:" >&2
	tail -n 30 "$work/serial.log" >&2 2>/dev/null
}

ssh-keygen -q -t ed25519 -N '' -C loadout-vm -f "$work/key" || die "could not make an ssh key"
port="$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')"
ssh_opts=(-i "$work/key" -p "$port" -o BatchMode=yes -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null
	-o LogLevel=ERROR -o ConnectTimeout=5 -o ServerAliveInterval=5 -o ServerAliveCountMax=6)
# shellcheck disable=SC2029 # callers build the remote commands here on purpose
G() { ssh "${ssh_opts[@]}" tester@127.0.0.1 "$@"; }

# boot DISK — the machine on DISK with a fresh cloud-init seed, in the background, until ssh answers
boot() {
	local disk="$1"
	rm -rf "$work/seed" "$work/seed.iso"
	mkdir "$work/seed"
	cat >"$work/seed/user-data" <<-EOF
		#cloud-config
		users:
		  - name: tester
		    shell: /bin/bash
		    sudo: ALL=(ALL) NOPASSWD:ALL
		    ssh_authorized_keys: ["$(cat "$work/key.pub")"]
		ssh_pwauth: false
		package_update: false
		package_upgrade: false
	EOF
	printf 'instance-id: loadout-%s-%s\nlocal-hostname: loadout-vm\n' "$stamp" "$RANDOM" >"$work/seed/meta-data"
	xorriso -as mkisofs -quiet -o "$work/seed.iso" -V cidata -J -r "$work/seed" 2>/dev/null ||
		die "could not make the cloud-init disk"
	: >"$work/serial.log"
	# virtio-gpu-pci: a KMS device without 3D, so Mesa renders in software; -display none, nothing on the Mac.
	# virtio-tablet-pci: a pointer the seat always has, so wlrctl's short-lived virtual pointers don't make
	# the seat's pointer come and go (a client would drop the click while it rebinds)
	qemu-system-aarch64 -machine virt -accel hvf -cpu host -smp 4 -m 4096 -bios "$firmware" -no-reboot \
		-drive file="$disk",if=virtio,format=qcow2 -drive file="$work/seed.iso",if=virtio,format=raw,readonly=on \
		-device virtio-gpu-pci,xres=1600,yres=1000 -display none \
		-device virtio-tablet-pci \
		-netdev user,id=net,hostfwd=tcp:127.0.0.1:"$port"-:22 -device virtio-net-pci,netdev=net \
		-serial file:"$work/serial.log" -monitor none -parallel none &
	QEMU_PID=$!
	local t0=$SECONDS
	wait_for "ssh into the machine" 240 G true || { console; return 1; }
	wait_for "cloud-init finished" 120 G cloud-init status --wait || { console; return 1; }
	say "booted in $((SECONDS - t0))s"
}
# halt — power the machine off and wait for qemu to go
halt() {
	G 'sudo sync' >/dev/null 2>&1
	G sudo systemctl poweroff >/dev/null 2>&1
	local deadline=$((SECONDS + 180))
	while kill -0 "$QEMU_PID" 2>/dev/null && [ "$SECONDS" -lt "$deadline" ]; do sleep 0.5; done
	kill -0 "$QEMU_PID" 2>/dev/null && { say "the machine did not power off" >&2; console; return 1; }
	wait "$QEMU_PID" 2>/dev/null
	QEMU_PID=''
}

# the package layer: once per package list, from the archive snapshot; unattended-upgrades and snapd go,
# so later boots neither hold apt's lock nor seed snaps
if [ ! -s "$layer" ]; then
	part="$cache/layer.$$.part"
	PARTIAL=("$part")
	qemu-img create -q -f qcow2 -b "$image" -F qcow2 "$part" 12G || die "could not make the package layer"
	say "building the package layer ($(basename "$layer")): ${packages[*]}"
	t0=$SECONDS
	boot "$part" || die "the machine did not boot to build the package layer"
	G "set -e
		sudo apt-get -o DPkg::Lock::Timeout=300 -qq purge -y unattended-upgrades snapd >/dev/null
		sudo apt-get -o DPkg::Lock::Timeout=300 -qq update --snapshot $snapshot
		sudo DEBIAN_FRONTEND=noninteractive apt-get -o DPkg::Lock::Timeout=300 -qq install -y \
			--no-install-recommends --snapshot $snapshot ${packages[*]} >/dev/null
		sudo apt-get clean" || die "could not install the packages"
	# the key goes and the machine powers off in one last call: sshd may die before its exit status reaches
	# here, so that status is ignored, and halt (which needs no ssh once poweroff has begun) waits for qemu
	G "sudo rm -f /home/tester/.ssh/authorized_keys; sudo cloud-init clean --logs; sudo systemctl --no-block poweroff" \
		>/dev/null 2>&1 || true
	halt || die "could not power off after installing the packages"
	mv "$part" "$layer" || die "could not move the package layer to $layer"
	PARTIAL=()
	say "package layer built in $((SECONDS - t0))s"
fi

# the binary: built in testing/linux's arm64 image, copied out of its target volume
say "building loadout, and the pattern and blurcheck examples, for aarch64 Linux"
"$src/testing/linux/cargo.sh" build -p loadout --bin loadout --example pattern --example blurcheck ||
	die "could not build loadout in the Linux image"
mkdir -p "$work/payload"
for bin in loadout examples/pattern examples/blurcheck; do
	docker run --rm -v loadout-linux-target:/target loadout-linux cat "/target/debug/$bin" >"$work/payload/${bin##*/}" ||
		die "could not copy $bin out of the loadout-linux-target volume"
	chmod 755 "$work/payload/${bin##*/}"
done
# the scripts source lib.sh beside them; lib.sh counts lit pixels with lit.py beside it (no ImageMagick there)
cp "$src/testing/linux/lib.sh" "$src/testing/linux/gui-e2e.sh" "$src/testing/linux/blur.sh" "$src/testing/vm/lit.py" \
	"$work/payload/"

qemu-img create -q -f qcow2 -b "$layer" -F qcow2 "$work/disk.qcow2" 12G || die "could not make the machine's disk"
say "booting Ubuntu 26.04 arm64 (hvf)"
boot "$work/disk.qcow2" || die "the machine did not boot"
COPYFILE_DISABLE=1 tar cf - --no-xattrs -C "$work/payload" . | G 'mkdir -p e2e && tar xf - -C e2e' ||
	die "could not copy the test into the machine"

# step SCRIPT DESKTOP PASS — one script in the machine, its output in $work/SCRIPT-DESKTOP.log; fails unless it
# exits 0 and prints PASS. ssh's own failure (255) is the link, not the test
FAILED=()
step() {
	local log="$work/${1%.sh}-$2.log" rc=0
	say "running testing/linux/$1 $2 in the machine"
	t0=$SECONDS
	G "sudo OUT=/var/tmp/e2e-out LOADOUT_BIN=\$HOME/e2e/loadout LOADOUT_EXAMPLES=\$HOME/e2e \
		timeout -k 10 ${LOADOUT_VM_TIMEOUT:-600} bash e2e/$1 $2" 2>&1 | tee "$log"
	rc=${PIPESTATUS[0]}
	say "$1 $2 finished in $((SECONDS - t0))s (exit $rc)"
	[ "$rc" -ne 255 ] || { console; die "the ssh link to the machine dropped"; }
	if [ "$rc" -ne 0 ] || ! grep -qx "$3" "$log"; then
		say "$1 $2 did not report a pass" >&2
		FAILED+=("$1 $2")
	fi
	cp "$log" "$out/" 2>/dev/null || true
}
mkdir -p "$out"
step gui-e2e.sh hyprland 'e2e: passed'
step blur.sh hyprland 'blur: passed'
step blur.sh kwin-drm 'blur: passed'

if ! G 'sudo tar cf - -C /var/tmp/e2e-out .' >"$work/artifacts.tar" || ! tar xf "$work/artifacts.tar" -C "$out"; then
	say "could not copy the artifacts back" >&2
fi
cp "$work/serial.log" "$out/"
say "artifacts: test-output/$stamp-hyprland/"
[ "${#FAILED[@]}" -eq 0 ] || { say "failed: ${FAILED[*]}" >&2; exit 1; }
# run-tests.sh counts `test result:` lines: one for this run's checks
echo "test result: ok. $(cat "$work"/*.log | grep -c '^ok: ') passed; 0 failed (hyprland gui e2e and blur checks)"
