# Modem boot test (Shannon SS310AP), RAM only

`cheip-cp.ko` follows Samsung's GPL `modem_v1` and `pmu-cp.c` (CONFIG_CP_SECURE_BOOT)
through the first steps of booting the modem. It never powers the modem on.

- `stage=0` claims the 120 MiB CP memory pool at 0xb0000000 and gives it back on unload.
- `stage=1` copies BOOT and MAIN from `modem.bin` (the RADIO partition) and
  `nv_data.bin` (from EFS) into it, then asks the secure world to check and lock
  the image (SMC 0x82000700, mode 0). The memory stays claimed until a restart.

Tested 13/12 on the SM-T585, kernel 7.3.8 #36: the check returns 0. Before it, the
secure world refuses to read CP_CTRL (error 11); after it, CP_CTRL_S reads 0 and
CP_CTRL_NS 0x6a0 (modem off, PWRON clear).

Firmware into RAM, read only (nothing goes into git):

    dd if=/dev/disk/by-partlabel/RADIO of=/run/ds/fw/modem.bin bs=1M count=35
    dd if=/dev/disk/by-partlabel/EFS of=/run/ds/efs.img bs=1M
    debugfs -R "dump /nv_data.bin /run/ds/fw/nv_data.bin" /run/ds/efs.img
    echo -n /run/ds/fw > /sys/module/firmware_class/parameters/path
    insmod cheip-cp.ko stage=1

Build: `make -C <kernel tree> ARCH=arm64 LLVM=1 M=$PWD modules`.
