// SPDX-License-Identifier: GPL-2.0
/*
 * Test only: keep the named clocks enabled while loaded, so a block the CP
 * touches cannot be gated under it. __clk_lookup is not exported: found
 * through kallsyms, itself found with a kprobe.
 */
#include <linux/module.h>
#include <linux/clk.h>
#include <linux/kprobes.h>

static char *names[1024];
static int n;
module_param_array(names, charp, &n, 0444);

static struct clk *held[1024];

static int __init clkon_init(void)
{
	typedef unsigned long (*lookup_t)(const char *);
	typedef struct clk *(*clk_lookup_t)(const char *);
	struct kprobe kp = { .symbol_name = "kallsyms_lookup_name" };
	clk_lookup_t lk;
	lookup_t lookup;
	int i, on = 0;

	if (register_kprobe(&kp))
		return -ENOENT;
	lookup = (lookup_t)kp.addr;
	unregister_kprobe(&kp);
	lk = (clk_lookup_t)lookup("__clk_lookup");
	if (!lk)
		return -ENOENT;
	for (i = 0; i < n; i++) {
		struct clk *c = lk(names[i]);

		if (!c || clk_prepare_enable(c)) {
			pr_info("clkon: %s failed\n", names[i]);
			continue;
		}
		held[i] = c;
		on++;
	}
	pr_info("clkon: %d of %d clocks held on\n", on, n);
	return 0;
}

static void __exit clkon_exit(void)
{
	int i;

	for (i = 0; i < n; i++)
		if (held[i])
			clk_disable_unprepare(held[i]);
}

module_init(clkon_init);
module_exit(clkon_exit);
MODULE_LICENSE("GPL");
