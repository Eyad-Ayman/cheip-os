// SPDX-License-Identifier: GPL-2.0
/*
 * Cheip OS: first steps of booting the Shannon SS310AP modem of the
 * Exynos 7870 (SM-T585), after Samsung's GPL modem_v1 + pmu-cp.c.
 * RAM-only test module. stage=0 claims the CP memory and reports;
 * stage=1 also copies BOOT/MAIN (from modem.bin, the RADIO partition)
 * and NV (nv_data.bin) into it and asks the secure world to check and
 * lock it (SMC 0x82000700 mode 0). stage=2 then starts the modem the
 * way ss310ap_on() does (mailbox values, the DRAM parameters, CP_CTRL
 * PWRON and START through the secure world), logs what it says on the
 * mailbox for run_secs seconds and powers it down again.
 */
#include <linux/module.h>
#include <linux/platform_device.h>
#include <linux/of_reserved_mem.h>
#include <linux/dma-mapping.h>
#include <linux/firmware.h>
#include <linux/arm-smccc.h>
#include <linux/io.h>
#include <linux/interrupt.h>
#include <linux/delay.h>
#include <linux/workqueue.h>

#define CP_SMC		0x82000700
#define CP_SMC_CLK	0x82001011
#define CP_BASE		0xb0000000UL
#define CP_SIZE		0x7800000UL
#define CP_VADDR	0x40000000UL	/* where the CP sees CP_BASE */

#define READ_CTRL	3
#define WRITE_CTRL	4
#define CP_CTRL_S	0
#define CP_CTRL_NS	1
#define CP_PWRON	BIT(1)
#define CP_START	BIT(3)
#define IPC_OFF		0x7400000UL	/* shmem,ipc_offset */
#define SYSRAM_PA	0xaffff000UL	/* deliver_cp */
#define MEM_BOOT_MAGIC	0x424F4F54	/* "BOOT", shmem_start_download() */

/* mailbox (mcu_ipc) and its slots, from modem-ss315ap-pdata.dtsi */
#define MB_INTCR0	0x0c
#define MB_INTMR0	0x10
#define MB_INTSR0	0x14
#define MB_INTGR1	0x1c
#define MB_ISSR(n)	(0x80 + 4 * (n))
#define MBX_AP2CP_MSG	0
#define MBX_CP2AP_MSG	1
#define MBX_CP2AP_STATUS 5
#define MBX_AP2CP_ACTIVE 6
#define MBX_CP2AP_ACTIVE 9
#define MBX_INFO	33

static int stage;
module_param(stage, int, 0444);
static int run_secs = 20;
module_param(run_secs, int, 0444);
static int sys_rev;
module_param(sys_rev, int, 0444);

struct toc { char name[12]; u32 off, load, size, crc, id; };

struct cheip_cp {
	void *va;
	dma_addr_t pa;
	struct device *dev;
	void __iomem *mbox;
	int irq;
	bool on;
	struct delayed_work off;
	struct delayed_work poll;
	u32 last[3];
	int polls;
};

static long smc(unsigned long a0, unsigned long a1, unsigned long a2, unsigned long a3)
{
	struct arm_smccc_res r;

	arm_smccc_smc(a0, a1, a2, a3, 0, 0, 0, 0, &r);
	return (long)r.a0;
}

/* CP_CTRL through the secure world: the value, or -1 */
static long ctrl_read(int reg)
{
	long r = smc(CP_SMC, READ_CTRL, 0, reg);

	return (r & 0xffff) ? -1 : (r >> 16) & 0xffff;
}

static long ctrl_write(int reg, unsigned long v)
{
	return smc(CP_SMC, WRITE_CTRL, v, reg);
}

static irqreturn_t mbox_irq(int irq, void *data)
{
	struct cheip_cp *cp = data;
	u32 st = readl(cp->mbox + MB_INTSR0) & 0xffff0000;

	writel(st, cp->mbox + MB_INTCR0);
	dev_info(cp->dev, "mailbox 0x%08x: msg 0x%04x status %u active %u\n", st,
		 readl(cp->mbox + MB_ISSR(MBX_CP2AP_MSG)),
		 readl(cp->mbox + MB_ISSR(MBX_CP2AP_STATUS)),
		 readl(cp->mbox + MB_ISSR(MBX_CP2AP_ACTIVE)));
	return IRQ_HANDLED;
}

static void cp_power_off(struct cheip_cp *cp)
{
	long ns = ctrl_read(CP_CTRL_NS);

	if (!cp->on)
		return;
	cp->on = false;
	if (ns >= 0)
		ctrl_write(CP_CTRL_NS, ns & ~CP_PWRON);
	dev_info(cp->dev, "modem off: S 0x%lx NS 0x%lx\n", ctrl_read(CP_CTRL_S), ctrl_read(CP_CTRL_NS));
}

/* the mailbox once a second, in case its interrupt does not reach us */
static void poll_work(struct work_struct *w)
{
	struct cheip_cp *cp = container_of(w, struct cheip_cp, poll.work);
	u32 v[3] = { readl(cp->mbox + MB_ISSR(MBX_CP2AP_MSG)),
		     readl(cp->mbox + MB_ISSR(MBX_CP2AP_STATUS)),
		     readl(cp->mbox + MB_ISSR(MBX_CP2AP_ACTIVE)) };

	if (memcmp(v, cp->last, sizeof(v)) || !(cp->polls % 5))
		dev_info(cp->dev, "%ds: msg 0x%04x status %u active %u, INTSR0 0x%08x INTMR0 0x%08x, magic 0x%08x access %u\n",
			 cp->polls, v[0], v[1], v[2], readl(cp->mbox + MB_INTSR0),
			 readl(cp->mbox + MB_INTMR0), *(u32 *)(cp->va + IPC_OFF),
			 *(u32 *)(cp->va + IPC_OFF + 4));
	memcpy(cp->last, v, sizeof(v));
	if (cp->on && ++cp->polls < run_secs)
		schedule_delayed_work(&cp->poll, HZ);
}

static void off_work(struct work_struct *w)
{
	cp_power_off(container_of(w, struct cheip_cp, off.work));
}

/* ss310ap_on() and ss310ap_boot_on() of Samsung's modem_v1 */
static int cp_start(struct platform_device *pdev, struct cheip_cp *cp)
{
	struct device *dev = &pdev->dev;
	void *sysram;
	long ns, s;
	int i, ret;

	cp->mbox = devm_platform_ioremap_resource_byname(pdev, "mailbox");
	if (IS_ERR(cp->mbox))
		return PTR_ERR(cp->mbox);
	cp->irq = platform_get_irq(pdev, 0);
	if (cp->irq < 0)
		return cp->irq;
	writel(0xffff, cp->mbox + MB_INTCR0 + 0x14);	/* INTCR1: clear */
	ret = devm_request_irq(dev, cp->irq, mbox_irq, 0, "cheip-cp", cp);
	if (ret)
		return ret;

	for (i = 0; i < 64; i++)
		writel(0, cp->mbox + MB_ISSR(i));
	/* system revision, single SIM (ds_det 0) */
	writel(sys_rev & 0xff, cp->mbox + MB_ISSR(MBX_INFO));

	sysram = memremap(SYSRAM_PA, 0x1000, MEMREMAP_WB);
	if (!sysram)
		return -ENOMEM;
	memcpy(cp->va + IPC_OFF + 0x1000, sysram, 0x800);
	memunmap(sysram);

	writel(1, cp->mbox + MB_ISSR(MBX_AP2CP_ACTIVE));
	/* the IPC area empty, with the boot magic (LINK_ATTR_DPRAM_MAGIC) */
	memset(cp->va + IPC_OFF, 0, 0x1000);
	*(volatile u32 *)(cp->va + IPC_OFF) = MEM_BOOT_MAGIC;
	wmb();

	ns = ctrl_read(CP_CTRL_NS);
	s = ctrl_read(CP_CTRL_S);
	if (ns < 0 || s < 0)
		return -EIO;
	cp->on = true;
	INIT_DELAYED_WORK(&cp->off, off_work);
	INIT_DELAYED_WORK(&cp->poll, poll_work);
	if (!(ns & CP_PWRON))
		dev_info(dev, "power on: %ld\n", ctrl_write(CP_CTRL_NS, ns | CP_PWRON));
	dev_info(dev, "start: %ld\n", ctrl_write(CP_CTRL_S, ctrl_read(CP_CTRL_S) | CP_START));
	dev_info(dev, "CP_CTRL now: S 0x%lx NS 0x%lx\n", ctrl_read(CP_CTRL_S), ctrl_read(CP_CTRL_NS));
	schedule_delayed_work(&cp->off, run_secs * HZ);
	schedule_delayed_work(&cp->poll, HZ);

	msleep(300);
	for (i = 0; i < 100 && !readl(cp->mbox + MB_ISSR(MBX_CP2AP_STATUS)); i++)
		usleep_range(10000, 20000);
	dev_info(dev, "cp_status %u after %d tries, cp2ap msg 0x%04x active %u\n",
		 readl(cp->mbox + MB_ISSR(MBX_CP2AP_STATUS)), i,
		 readl(cp->mbox + MB_ISSR(MBX_CP2AP_MSG)),
		 readl(cp->mbox + MB_ISSR(MBX_CP2AP_ACTIVE)));
	return 0;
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
	cp->dev = dev;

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
	if (stage >= 2 && ret == 0) {
		int e = cp_start(pdev, cp);

		if (e)
			dev_err(dev, "modem start failed: %d\n", e);
	}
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

	if (cp->on) {
		cancel_delayed_work_sync(&cp->off);
		cancel_delayed_work_sync(&cp->poll);
		cp_power_off(cp);
	}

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
