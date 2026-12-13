// SPDX-License-Identifier: GPL-2.0
/* Test only: keep the named regulators enabled while loaded. */
#include <linux/module.h>
#include <linux/regulator/consumer.h>

static char *names[16];
static int n;
module_param_array(names, charp, &n, 0444);
static struct regulator *held[16];

static int __init regon_init(void)
{
	int i;

	for (i = 0; i < n; i++) {
		struct regulator *r = regulator_get(NULL, names[i]);

		if (IS_ERR(r)) {
			pr_info("regon: %s: get %ld\n", names[i], PTR_ERR(r));
			continue;
		}
		pr_info("regon: %s: was %s, %d uV, enable %d\n", names[i],
			regulator_is_enabled(r) ? "on" : "off",
			regulator_get_voltage(r), regulator_enable(r));
		held[i] = r;
	}
	return 0;
}

static void __exit regon_exit(void)
{
	int i;

	for (i = 0; i < n; i++)
		if (held[i]) {
			regulator_disable(held[i]);
			regulator_put(held[i]);
		}
}

module_init(regon_init);
module_exit(regon_exit);
MODULE_LICENSE("GPL");
