#!/bin/sh
# Build plain postmarketOS (console UI) for the Galaxy Tab A 10.1 LTE
# (samsung-gtaxllte) with this folder's kernel and device packages.
# Runs in GitHub Actions (.github/workflows/gtaxllte.yml) or on any Linux PC.
#
# Inputs:
#   CHEIP_OUT       where to put the results (default: <repo>/out-gtaxllte)
#   PMOS_PASSWORD   password of the "user" account on the tablet
#
# Output in $CHEIP_OUT:
#   boot.img                  kernel + initramfs + DT image, for the BOOT partition
#   samsung-gtaxllte.img.zst  root filesystem image
#   SHA256SUMS
set -eu

DEVICE_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$DEVICE_DIR/../.." && pwd)"
CHEIP_OUT="${CHEIP_OUT:-$REPO_ROOT/out-gtaxllte}"
: "${PMOS_PASSWORD:?set PMOS_PASSWORD}"
PMB_VERSION="${PMB_VERSION:-3.13.0}"

export PATH="$HOME/.local/bin:$PATH"
if ! command -v pmbootstrap >/dev/null; then
	git clone --depth 1 --branch "$PMB_VERSION" \
		https://gitlab.postmarketos.org/postmarketOS/pmbootstrap.git "$HOME/pmbootstrap"
	mkdir -p "$HOME/.local/bin"
	ln -sf "$HOME/pmbootstrap/pmbootstrap.py" "$HOME/.local/bin/pmbootstrap"
fi

# Defaults everywhere; the device is set below, once its package is in pmaports
yes '' | pmbootstrap init >/dev/null
APORTS="$(pmbootstrap config aports)"

# pmbootstrap wants the folder named like the package: our kernel replaces
# pmaports' linux-postmarketos-exynos7870 folder
KDIR="$APORTS/device/testing/linux-postmarketos-exynos7870"
rm -rf "$APORTS/device/testing/device-samsung-gtaxllte" "$KDIR"
cp -r "$DEVICE_DIR/pmaports/device-samsung-gtaxllte" "$APORTS/device/testing/"
mkdir -p "$KDIR"
cp "$DEVICE_DIR/kernel/"* "$KDIR/"

pmbootstrap config device samsung-gtaxllte
pmbootstrap config ui console
pmbootstrap config hostname gtaxllte
# openrc: its initramfs is far smaller than systemd's, and boot.img must fit BOOT
pmbootstrap config service_manager openrc

pmbootstrap install --password "$PMOS_PASSWORD"
pmbootstrap export /tmp/pmos-export

mkdir -p "$CHEIP_OUT"
cp -L /tmp/pmos-export/boot.img "$CHEIP_OUT/boot.img"

# The tablet's BOOT partition (mmcblk0p9) is 32 MiB: never ship a bigger boot.img
BOOT_MAX=33554432
BOOT_SIZE=$(stat -c %s "$CHEIP_OUT/boot.img")
echo "boot.img: $BOOT_SIZE bytes (BOOT partition: $BOOT_MAX)"
if [ "$BOOT_SIZE" -gt "$BOOT_MAX" ]; then
	echo "ERROR: boot.img is bigger than the BOOT partition" >&2
	exit 1
fi
zstd -19 -T0 -f -o "$CHEIP_OUT/samsung-gtaxllte.img.zst" /tmp/pmos-export/samsung-gtaxllte.img
cd "$CHEIP_OUT" && sha256sum boot.img samsung-gtaxllte.img.zst > SHA256SUMS
ls -l "$CHEIP_OUT"
