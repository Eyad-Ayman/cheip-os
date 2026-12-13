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

Results on 13/12:

1. stage 2, no handshake: CP_CTRL S 0x8 NS 0x6a2, cp_status 1 within 300 ms,
   then silence.
2. With the stock handshake (from this tablet's stock last_kmsg and cbd):
   boot magic and ap_status 1, then BOOT_DONE 0x900D as an SIPC5 frame
   (fc d7 08 00 0d 90 00 00) at +0x3000 with the head at +0x18: the CP
   answered 0xA00D within 1 ms (mailbox msg 0x83), its frame at +0x200000
   with the head at +0x20.
3. With the RX address fixed, the tablet froze during the test (after FIN
   or CP_START); the console log in pstore had nothing, as the console log
   level hid the module's lines. Next run: printk level 8 first.
4. Log streamed to the PC (cat /proc/kmsg over ssh): BOOT_DONE -> 0xA00D and
   FIN -> 0xAF00, both right, the CP frames at +0x200000. The tablet froze
   within 0.7 s after FIN, before CP_START (stock: 0.9 s), with nothing
   more in the log. After FIN the CP runs MAIN. Suspects: the CP area is a
   reusable CMA pool, so it stays in Linux's cached linear map, and a
   speculative read of it once the CP owns it can stall the bus (stock
   keeps it out of the linear map); or a clock or power domain the CP needs
   that Linux has turned off.
5. Mailbox interrupt off after FIN, heartbeat every 50 ms: Linux ran fine
   for 650 ms with no mailbox traffic; the CP then set cp2ap_active 1 (MAIN
   running) and the tablet froze at once (screen frozen, no upload mode).
   Hiding the CP area from the linear map changed nothing. Next: CPU deep
   idle states off first (stock Samsung checks the CP before deep idle).
6. CPU deep idle off (cpuidle state1 "cpu-sleep" disabled on all CPUs, only
   WFI left): the same freeze within 50 ms of cp2ap_active 1. Not idle.
   Left: the CP touching an AP-side block whose clock or power Linux has
   turned off at runtime (clk_ignore_unused and pd_ignore_unused only
   cover boot).
7. All 103 clocks with enable count 0 held on (clkon/, no genpd domains
   exist in this kernel): the same freeze. Not a gated clock.
   Found: vdd_ldo8 is always-on in stock but declared here without
   always-on or a consumer, so regulator late cleanup turns it off 30 s
   after boot. Next: regon/ holds it on before the CP runs.
8. Rails: vdd_ldo8 stays on in the running kernel (the dts read before was
   an older copy). The rails off at 45 s are cameras, mmc2 and ldo28, which
   stock leaves to the bootloader; Linux may not switch ldo28 (enable
   -EPERM), so the bootloader left it off. With ldo28 tried, the same freeze.
   The PMIC is on hsi2c@10510000 in stock too.
   Ruled out so far: linear map, mailbox irq, CPU idle, gated clocks, rails.
   Left: chip-level setup the stock kernel does at boot that mainline does
   not (the PMU/CAL tables, the CP's view of AP peripherals), which needs
   reading the stock power-cal code next.
9. Lead: stock gtaxllte sets samsung,hsi2c-batcher on hsi2c@10510000 (the
   S2MPU05 bus, "HSI2C_MIF_AP"): the AP and the CP share it through the
   batcher's hardware semaphore (second reg 0x10500180 is in the mailbox
   block). Mainline i2c-exynos5 has no batcher, so Linux drives the bus
   while the CP's MAIN uses it (CPU voltage writes through buck1). Test:
   cpufreq and devfreq pinned to performance, so Linux stays off the bus.
10. cpufreq and devfreq pinned: the same freeze. Next: the bit stock
    i2c-exynos5 sets without the batcher (mailbox+0x1c0 bit 3), module
    param hsi2c_ap=1.
11. mailbox+0x1c0 was 0, set to 0x8 (hsi2c_ap=1): the same freeze at
    cp2ap_active 1. Still open: the batcher itself (the CP may need the AP
    side in batcher mode), or setup done by stock that has no trace in the
    kernel (sboot, EL3). A real batcher in i2c-exynos5 needs a kernel
    build and flash to test.
12. Test kernel #37 (branch gtaxllte-modem-batcher, kernel patch 0004): an
    optional batcher path in i2c-exynos5 for the PMIC bus, off by default
    (i2c_exynos5.batcher). Boot image: the deep-sleep boot.img with only
    the kernel swapped (ramdisk and dt byte-identical).
13. Kernel #38 (batcher variants): batcher=1 (stock 10-bit reads) hangs on
    every read (state 0x200, RX FIFO empty); batcher=3 and 7 (7-bit reads)
    work for the RTC, regulators and cpufreq voltage writes. With batcher=7
    on before the CP starts: the same freeze at cp2ap_active 1. The PMIC
    bus sharing is not the cause (or not the only one).
14. Missed until now: stock sets the mailbox info slot (33) to sys_rev 6
    (androidboot.revision=6, "sys_rev:6, ds_det:0 (0x6)" in last_kmsg); every
    test here sent 0. The CP's MAIN likely picks its board setup from it.
    Next: sys_rev=6 (with batcher=7).
15. sys_rev=6 with batcher=7: the same freeze. Also checked in stock:
    change_cp_pmu_manual_reset() is a no-op on this board (no S2MPU01A),
    uart_sel only writes UART_IO_SHARE_CTRL to AP; the CP_FAIL (SPI 18)
    and CP_WDT (SPI 479) lines are crash paths only.
