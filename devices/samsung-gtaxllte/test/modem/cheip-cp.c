// SPDX-License-Identifier: GPL-2.0
/*
 * Cheip OS: first steps of booting the Shannon SS310AP modem of the
 * Exynos 7870 (SM-T585), after Samsung's GPL modem_v1 + pmu-cp.c.
 * RAM-only test module. stage=0 claims the CP memory and reports;
 * stage=1 also copies BOOT/MAIN (from modem.bin, the RADIO partition)
 * and NV (nv_data.bin) into it and asks the secure world to check and
 * lock it (SMC 0x82000700 mode 0). It never powers the modem on.
 */
#include <linux/module.h>
#include <linux/platform_device.h>
#include <linux/of_reserved_mem.h>
#include <linux/dma-mapping.h>
#include <linux/firmware.h>
#include <linux/arm-smccc.h>
#include <linux/io.h>

#define CP_SMC		0x82000700
#define CP_SMC_CLK	0x82001011
#define CP_BASE		0xb0000000UL
#define CP_SIZE		0x7800000UL
#define CP_VADDR	0x40000000UL	/* where the CP sees CP_BASE */

static int stage;
module_param(stage, int, 0444);

struct toc { char name[12]; u32 off, load, size, crc, id; };

struct cheip_cp { void *va; dma_addr_t pa; };

static long smc(unsigned long a0, unsigned long a1, unsigned long a2, unsigned long a3)
{
	struct arm_smccc_res r;

	arm_smccc_smc(a0, a1, a2, a3, 0, 0, 0, 0, &r);
	return (long)r.a0;
}

static const struct toc *find(const struct firmware *fw, const char *n)
{
	const struct toc *t = (const void *)fw->data;
	int i;

	for (i = 0; i < 16 && (i + 1) * sizeof(*t) <= fw->size; i++)
		if (!strncmp(t[i].name, n, sizeof(t[i].name)))
			return &t[i];
	return NULL;
}

static int put(struct device *dev, struct cheip_cp *cp, const struct toc *t,
	       const u8 *src, size_t avail)
{
	unsigned long o = t->load - CP_VADDR;

	if (t->load < CP_VADDR || o + t->size > CP_SIZE || t->size > avail) {
		dev_err(dev, "%.12s does not fit (load %x size %x)\n", t->name, t->load, t->size);
		return -EINVAL;
	}
	memcpy(cp->va + o, src, t->size);
	dev_info(dev, "%.12s: %u bytes at CP 0x%08x\n", t->name, t->size, t->load);
	return 0;
}

static int cp_probe(struct platform_device *pdev)
{
	struct device *dev = &pdev->dev;
	const struct firmware *fw = NULL, *nv = NULL;
	const struct toc *boot, *main_, *nvt;
	struct cheip_cp *cp;
	int ret;

	cp = devm_kzalloc(dev, sizeof(*cp), GFP_KERNEL);
	if (!cp)
		return -ENOMEM;
	platform_set_drvdata(pdev, cp);

	ret = of_reserved_mem_device_init(dev);
	if (ret)
		return dev_err_probe(dev, ret, "no CP memory pool\n");
	dma_set_mask_and_coherent(dev, DMA_BIT_MASK(32));
	cp->va = dma_alloc_coherent(dev, CP_SIZE, &cp->pa, GFP_KERNEL);
	if (!cp->va || cp->pa != CP_BASE) {
		dev_err(dev, "CP memory at %pad, want 0x%lx\n", &cp->pa, CP_BASE);
		ret = -ENOMEM;
		goto free;
	}
	dev_info(dev, "CP memory claimed: %pad + 0x%lx\n", &cp->pa, CP_SIZE);
	dev_info(dev, "CP_CTRL read: S 0x%lx NS 0x%lx\n", smc(CP_SMC, 3, 0, 0), smc(CP_SMC, 3, 0, 1));
	if (stage < 1)
		return 0;

	ret = request_firmware(&fw, "modem.bin", dev);
	if (ret)
		goto free;
	ret = request_firmware(&nv, "nv_data.bin", dev);
	if (ret)
		goto free;
	boot = find(fw, "BOOT");
	main_ = find(fw, "MAIN");
	nvt = find(fw, "NV");
	if (!boot || !main_ || !nvt) {
		dev_err(dev, "modem.bin has no BOOT/MAIN/NV\n");
		ret = -EINVAL;
		goto rel;
	}
	memset(cp->va, 0, CP_SIZE);
	ret = put(dev, cp, boot, fw->data + boot->off, fw->size - boot->off) ?:
	      put(dev, cp, main_, fw->data + main_->off, fw->size - main_->off) ?:
	      put(dev, cp, nvt, nv->data, nv->size);
	if (ret)
		goto rel;

	smc(CP_SMC_CLK, 0, 0, 0);
	ret = smc(CP_SMC, 0, boot->size, main_->size);
	smc(CP_SMC_CLK, 1, 0, 0);
	dev_info(dev, "secure check of the modem image: %d\n", ret);
	dev_info(dev, "CP_CTRL read: S 0x%lx NS 0x%lx\n", smc(CP_SMC, 3, 0, 0), smc(CP_SMC, 3, 0, 1));
	/* Once locked, the CP memory is the secure world's: keep it claimed. */
	release_firmware(nv);
	release_firmware(fw);
	return 0;
rel:
	release_firmware(nv);
	release_firmware(fw);
free:
	if (cp->va)
		dma_free_coherent(dev, CP_SIZE, cp->va, cp->pa);
	cp->va = NULL;
	of_reserved_mem_device_release(dev);
	return ret;
}

static void cp_remove(struct platform_device *pdev)
{
	struct cheip_cp *cp = platform_get_drvdata(pdev);

	/* After a secure check the memory may be locked: never give it back. */
	if (cp->va && stage < 1) {
		dma_free_coherent(&pdev->dev, CP_SIZE, cp->va, cp->pa);
		of_reserved_mem_device_release(&pdev->dev);
	}
}

static const struct of_device_id cp_of[] = {
	{ .compatible = "cheip,exynos7870-ss310ap" }, { }
};
MODULE_DEVICE_TABLE(of, cp_of);

static struct platform_driver cp_drv = {
	.probe = cp_probe, .remove = cp_remove,
	.driver = { .name = "cheip-cp", .of_match_table = cp_of },
};
module_platform_driver(cp_drv);
MODULE_DESCRIPTION("Cheip OS SS310AP modem boot test");
MODULE_LICENSE("GPL");
