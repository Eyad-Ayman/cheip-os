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

rm -rf "$APORTS/device/testing/device-samsung-gtaxllte" \
       "$APORTS/device/testing/linux-cheip-gtaxllte" \
       "$APORTS/device/testing/linux-postmarketos-exynos7870"
cp -r "$DEVICE_DIR/pmaports/device-samsung-gtaxllte" "$APORTS/device/testing/"
mkdir -p "$APORTS/device/testing/linux-cheip-gtaxllte"
cp "$DEVICE_DIR/kernel/"* "$APORTS/device/testing/linux-cheip-gtaxllte/"

pmbootstrap config device samsung-gtaxllte
pmbootstrap config ui console
pmbootstrap config hostname gtaxllte

pmbootstrap install --password "$PMOS_PASSWORD"
pmbootstrap export /tmp/pmos-export

mkdir -p "$CHEIP_OUT"
cp -L /tmp/pmos-export/boot.img "$CHEIP_OUT/boot.img"
zstd -19 -T0 -f -o "$CHEIP_OUT/samsung-gtaxllte.img.zst" /tmp/pmos-export/samsung-gtaxllte.img
cd "$CHEIP_OUT" && sha256sum boot.img samsung-gtaxllte.img.zst > SHA256SUMS
ls -l "$CHEIP_OUT"
