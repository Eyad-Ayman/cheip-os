// SPDX-License-Identifier: GPL-2.0
/*
 * Exynos 7870 PMU CPU options for core power-down, as the vendor kernel
 * sets them at boot (drivers/soc/samsung/pwrcal/S5E7870/S5E7870-syspwr.c,
 * init_pmu_cpu_option). Test tool, loaded by hand, never at boot.
 *
 *   insmod cheip-cpupmu.ko            read and print the registers only
 *   insmod cheip-cpupmu.ko apply=1    set the vendor options, print again
 *
 * Registers (PMU at 0x10480000): CPUCLn_CPUm_CONFIGURATION/STATUS/OPTION
 * at 0x2000 + 0x200*n + 0x80*m (+0, +4, +8), DURATION0 at +0x10.
 */
#include <linux/module.h>
#include <linux/io.h>

#define PMU_CPU_BASE	0x10482000
#define PMU_CPU_SIZE	0x400

/* OPTION bits */
#define USE_SC_COUNTER		BIT(0)
#define USE_SC_FEEDBACK		BIT(1)
#define USE_MEMPWRDOWN_FEEDBACK	BIT(3)
#define USE_STANDBYWFI		BIT(16)
#define USE_STANDBYWFE		BIT(24)
#define USE_SMPEN		BIT(28)

static bool apply;
module_param(apply, bool, 0444);
MODULE_PARM_DESC(apply, "set the vendor CPU options (default: read only)");

static void __iomem *pmu;

static void show(const char *when)
{
	int n, m;

	for (n = 0; n < 2; n++)
		for (m = 0; m < 4; m++) {
			void __iomem *c = pmu + 0x200 * n + 0x80 * m;

			pr_info("cheip-cpupmu %s: cl%d cpu%d config=%08x status=%08x option=%08x duration0=%08x\n",
				when, n, m, readl(c), readl(c + 4), readl(c + 8), readl(c + 0x10));
		}
}

static int __init cpupmu_init(void)
{
	int n, m;

	pmu = ioremap(PMU_CPU_BASE, PMU_CPU_SIZE);
	if (!pmu)
		return -ENOMEM;
	show("before");
	if (apply) {
		for (n = 0; n < 2; n++)
			for (m = 0; m < 4; m++) {
				void __iomem *c = pmu + 0x200 * n + 0x80 * m;
				u32 o = readl(c + 8), d = readl(c + 0x10);

				o |= USE_SC_COUNTER | USE_SMPEN | USE_STANDBYWFI | USE_MEMPWRDOWN_FEEDBACK;
				o &= ~(USE_STANDBYWFE | USE_SC_FEEDBACK);
				writel(o, c + 8);
				/* pwrcal_setf(duration0, 0x8, 0xf, 0x3), (…, 0x4, 0xf, 0x3) */
				d = (d & ~(0xf << 8)) | (0x3 << 8);
				d = (d & ~(0xf << 4)) | (0x3 << 4);
				writel(d, c + 0x10);
			}
		show("after");
	}
	return 0;
}

static void __exit cpupmu_exit(void)
{
	iounmap(pmu);
}

module_init(cpupmu_init);
module_exit(cpupmu_exit);
MODULE_LICENSE("GPL");
MODULE_DESCRIPTION("Exynos 7870 PMU CPU options for core power-down (test)");
