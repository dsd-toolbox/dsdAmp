#!/bin/bash
# Runs the ALSA loopback test of the simulated DAC (docs/dac-matrix.md) in a small virtual
# machine: Ubuntu's generic kernel, snd-aloop, and nothing else but the test.
#
#   .github/scripts/loopback-vm.sh TEST_BINARY [WORK_DIR]
#
# Why a virtual machine: snd-aloop is a kernel module, and the kernels of the hosted runners
# are built without sound (CONFIG_SND is off in Ubuntu's azure and aws 7.0 kernels, and no
# package adds it). The generic kernel of the same Ubuntu release has it.
#
# Needs an Ubuntu host with qemu-system-x86 or qemu-system-arm, busybox-static, cpio,
# kmod and zstd.
# It uses KVM when /dev/kvm is usable and emulation otherwise. The exit status is 0 only when
# the guest reports that the test ran and passed; a guest that does not boot, does not load the
# module, runs no test or never finishes is a failure.
set -euo pipefail

test_bin=$(realpath "${1:?usage: loopback-vm.sh TEST_BINARY [WORK_DIR]}")
work=${2:-$(mktemp -d)}
mkdir -p "$work"
work=$(realpath "$work")
# The meta package names the current kernel of this Ubuntu release.
meta=${LOOPBACK_KERNEL_META:-linux-image-generic-hwe-$(. /etc/os-release && echo "$VERSION_ID")}
limit=${LOOPBACK_TIMEOUT:-600}

fail() { echo "loopback-vm: $*" >&2; exit 1; }

machine=$(uname -m)
case "$machine" in
    x86_64)  qemu=(qemu-system-x86_64 -machine q35); console=ttyS0 ;;
    aarch64) qemu=(qemu-system-aarch64 -machine virt); console=ttyAMA0 ;;
    *) fail "no guest for $machine" ;;
esac
if [[ -r /dev/kvm && -w /dev/kvm ]]; then
    qemu+=(-accel kvm -cpu host)
else
    qemu+=(-accel tcg -cpu max)
fi

# --- Kernel: unpacked, not installed. apt checks the packages' signatures.
release=$(apt-cache depends "$meta" | sed -n 's/^ *Depends: linux-image-\([0-9].*-generic\)$/\1/p' | head -n 1)
[[ -n "$release" ]] || fail "$meta names no kernel"
kernel=$work/kernel
rm -rf "$kernel" "$work/root"
mkdir -p "$kernel" "$work/debs"
packages=("linux-image-$release" "linux-modules-$release")
# Kernels before 7.0 keep the sound modules in a package of their own.
if apt-cache show "linux-modules-extra-$release" >/dev/null 2>&1; then
    packages+=("linux-modules-extra-$release")
fi
echo "Guest kernel: $release (${packages[*]})"
(cd "$work/debs" && rm -f ./*.deb && apt-get download "${packages[@]}")
for deb in "$work"/debs/*.deb; do dpkg-deb -x "$deb" "$kernel"; done
# On a merged-/usr release the modules may sit under usr/lib.
[[ -d "$kernel/lib/modules" ]] || ln -s usr/lib "$kernel/lib"
depmod -b "$kernel" "$release"
image=$kernel/boot/vmlinuz-$release
# The aarch64 kernel is an EFI "zboot" image. QEMU 8.2 unpacks only the gzip kind and Ubuntu's
# is zstd, so unpack it here. Its header: "zimg" at byte 4, then the payload's offset and
# size as 32-bit little-endian numbers, and the compression's name at byte 24.
if [[ "$(head -c 8 "$image" | tail -c 4 | tr -d '\0')" == zimg ]]; then
    kind=$(head -c 32 "$image" | tail -c 8 | tr -d '\0')
    [[ "$kind" == zstd* ]] || fail "unknown zboot compression: $kind"
    read -r offset size < <(od -An -tu4 -j8 -N8 "$image")
    dd if="$image" iflag=skip_bytes,count_bytes skip="$offset" count="$size" bs=1M status=none |
        zstd -q -d -o "$kernel/Image"
    image=$kernel/Image
fi

# --- Initramfs: busybox, the modules snd-aloop needs, the test and its libraries.
root=$work/root
mkdir -p "$root"/{bin,dev,proc,sys,tmp,modules,usr/share}
cp "$(command -v busybox)" "$root/bin/busybox"
modules=$(modprobe -d "$kernel" -S "$release" --show-depends snd-aloop | awk '$1 == "insmod" { print $2 }')
[[ -n "$modules" ]] || fail "$release has no snd-aloop"
n=100
for module in $modules; do
    name=$(basename "$module")
    case "$module" in
        *.zst) zstd -q -d "$module" -o "$root/modules/$n-${name%.zst}" ;;
        *.ko)  cp "$module" "$root/modules/$n-$name" ;;
        *) fail "unknown module compression: $name" ;;
    esac
    n=$((n + 1))
done
cp "$test_bin" "$root/bin/loopback-test"
libraries=$(ldd "$test_bin")
if grep -q 'not found' <<<"$libraries"; then fail "missing library: $libraries"; fi
for library in $(grep -o '/[^ ]*' <<<"$libraries"); do
    install -D "$(realpath "$library")" "$root$library"
done
cp -rL /usr/share/alsa "$root/usr/share/alsa"

cat >"$root/init" <<'INIT'
#!/bin/busybox sh
/bin/busybox --install -s /bin
export PATH=/bin
mount -t proc proc /proc
mount -t sysfs sysfs /sys
mount -t devtmpfs devtmpfs /dev
status=0
for module in /modules/*; do insmod "$module" || status=90; done
cat /proc/asound/cards
if [ "$status" = 0 ]; then
    DSDAMP_ALOOP=1 RUST_BACKTRACE=1 /bin/loopback-test loopback --nocapture --test-threads=1
    status=$?
fi
echo "loopback-vm-status=$status"
sync
poweroff -f
INIT
chmod +x "$root/init"
(cd "$root" && find . -print0 | cpio --null -o -H newc --quiet) | gzip -1 >"$work/initramfs.gz"

# --- Run. panic=-1 with -no-reboot ends the virtual machine when the guest kernel panics.
log=$work/console.log
qemu+=(-m 1024 -smp 2 -nodefaults -no-user-config -nographic -no-reboot -serial stdio
    -kernel "$image" -initrd "$work/initramfs.gz"
    -append "console=$console panic=-1 quiet")
echo "Guest: ${qemu[*]}"
rc=0
timeout --kill-after=10 "$limit" "${qemu[@]}" </dev/null | tr -d '\r' | tee "$log" || rc=$?
[[ $rc -eq 0 ]] || fail "the virtual machine ended with status $rc (124 is the $limit s limit)"
grep -q '^loopback-vm-status=0$' "$log" || fail "the guest did not report a pass"
grep -Eq '^test result: ok\. [1-9][0-9]* passed; 0 failed; 0 ignored' "$log" || fail "no test ran in the guest"
echo "loopback-vm: passed on $release"
