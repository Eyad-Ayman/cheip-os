# Deep sleep test (core power-down)

The kernel of this branch carries the Exynos 7870's core power-down idle
state switched off at boot (`cheip,off-at-boot`, kernel patch 0003): it
boots exactly as before. The state was disabled upstream because the board
locked up under load with it; the vendor kernel sets the PMU CPU options
first (`init_pmu_cpu_option`), which mainline never does. This test sets
them and turns the state on step by step, from RAM only.

1. Flash `boot-deepsleep.img` (keep the build's own boot.img to go back).
2. `cheip-cpupmu.ko` built against that kernel, copied to /tmp with
   `run-test.sh`.
3. `run-test.sh read` (look), `prep`, `on 3`, `load 120`, `show`;
   then `on 1 2 3`, then the other cluster, then cpu0.
4. A freeze: hold Power + Volume down to restart. Nothing was saved.
