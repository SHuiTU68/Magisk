// SPDX-License-Identifier: GPL-2.0-only
/*
 * avc_spoof - disguise SELinux AVC audit records as another domain
 *
 * Inspired by KernelSU's avc_spoof feature.  A kprobe is installed on the
 * SELinux audit slow path (slow_avc_audit()).  When enabled, denial records
 * whose source or target SID matches a configured domain (by default the
 * Magisk root domain, u:r:magisk:s0) are rewritten before they are emitted,
 * so that audit logs show them as an ordinary app domain
 * (u:r:priv_app:s0:c512,c768) instead.  Only the audit output is touched;
 * access checks and the policy itself are not modified.
 *
 * Module parameters (/sys/module/avc_spoof/parameters/):
 *   enabled       1 to enable rewriting, 0 to disable (default 0)
 *   spoof_source  rewrite denials whose source is src_ctx (default 1)
 *   spoof_target  rewrite denials whose target is src_ctx (default 1)
 *   ignore_uid0   skip denials triggered by uid 0 (default 0)
 *   src_ctx       domain context to disguise (default "u:r:magisk:s0")
 *   dst_ctx       replacement context (default "u:r:priv_app:s0:c512,c768")
 *
 * Build out-of-tree against the target kernel source, e.g.:
 *   make -C <kernel-src> M=$PWD ARCH=arm64 LLVM=1 modules
 * See docs/avc_spoof.md for the full guide.
 */

#include <linux/cred.h>
#include <linux/kernel.h>
#include <linux/kprobes.h>
#include <linux/module.h>
#include <linux/string.h>
#include <linux/version.h>

#define AVC_SPOOF_DEFAULT_SRC "u:r:magisk:s0"
#define AVC_SPOOF_DEFAULT_DST "u:r:priv_app:s0:c512,c768"

static bool enabled;
static bool spoof_source = true;
static bool spoof_target = true;
static bool ignore_uid0;
static char *src_ctx = AVC_SPOOF_DEFAULT_SRC;
static char *dst_ctx = AVC_SPOOF_DEFAULT_DST;

static u32 src_sid;
static u32 dst_sid;
static bool sids_ready;

typedef int (*secctx_to_secid_fn)(const char *secctx, u32 secctx_len, u32 *secid);
static secctx_to_secid_fn secctx_to_secid_fn_ptr;

static int avc_spoof_resolve_sids(void);

/*
 * Look up a kernel symbol address through a temporary kprobe.  This works
 * for non-exported symbols as well, as long as CONFIG_KPROBES is available.
 */
static unsigned long avc_spoof_lookup_symbol(const char *name)
{
	struct kprobe kp = {
		.symbol_name = name,
	};
	unsigned long addr;

	if (register_kprobe(&kp))
		return 0;
	addr = (unsigned long)kp.addr;
	unregister_kprobe(&kp);
	return addr;
}

static int avc_spoof_resolve_sids(void)
{
	int ret;

	if (READ_ONCE(sids_ready))
		return 0;

	if (!secctx_to_secid_fn_ptr) {
		secctx_to_secid_fn_ptr =
			(secctx_to_secid_fn)avc_spoof_lookup_symbol("security_secctx_to_secid");
		if (!secctx_to_secid_fn_ptr) {
			pr_err("avc_spoof: security_secctx_to_secid not found\n");
			return -ENOENT;
		}
	}

	ret = secctx_to_secid_fn_ptr(src_ctx, strlen(src_ctx), &src_sid);
	if (ret) {
		pr_warn("avc_spoof: cannot resolve source context '%s': %d\n", src_ctx, ret);
		return ret;
	}
	ret = secctx_to_secid_fn_ptr(dst_ctx, strlen(dst_ctx), &dst_sid);
	if (ret) {
		pr_warn("avc_spoof: cannot resolve destination context '%s': %d\n", dst_ctx, ret);
		return ret;
	}

	smp_store_release(&sids_ready, true);
	pr_info("avc_spoof: disguising %s (sid %u) as %s (sid %u)\n",
		src_ctx, src_sid, dst_ctx, dst_sid);
	return 0;
}

static int avc_spoof_parse_bool(const char *val, bool *res)
{
	if (!val)
		return -EINVAL;
	while (*val == ' ' || *val == '\t' || *val == '\n')
		val++;
	switch (*val) {
	case '1':
	case 'y':
	case 'Y':
		*res = true;
		return 0;
	case '0':
	case 'n':
	case 'N':
		*res = false;
		return 0;
	default:
		return -EINVAL;
	}
}

static int avc_spoof_enabled_set(const char *val, const struct kernel_param *kp)
{
	bool v = false;
	int ret;

	ret = avc_spoof_parse_bool(val, &v);
	if (ret)
		return ret;
	if (v) {
		ret = avc_spoof_resolve_sids();
		if (ret)
			return ret;
	}
	WRITE_ONCE(enabled, v);
	pr_info("avc_spoof: enabled=%d\n", v);
	return 0;
}

static const struct kernel_param_ops avc_spoof_enabled_ops = {
	.set = avc_spoof_enabled_set,
	.get = param_get_bool,
};
module_param_cb(enabled, &avc_spoof_enabled_ops, &enabled, 0644);
MODULE_PARM_DESC(enabled, "Enable AVC audit log spoofing (default 0)");

module_param(spoof_source, bool, 0644);
MODULE_PARM_DESC(spoof_source, "Rewrite denials whose source context is src_ctx");
module_param(spoof_target, bool, 0644);
MODULE_PARM_DESC(spoof_target, "Rewrite denials whose target context is src_ctx");
module_param(ignore_uid0, bool, 0644);
MODULE_PARM_DESC(ignore_uid0, "Do not rewrite denials triggered by uid 0");
module_param(src_ctx, charp, 0644);
MODULE_PARM_DESC(src_ctx, "Domain context to disguise");
module_param(dst_ctx, charp, 0644);
MODULE_PARM_DESC(dst_ctx, "Replacement context shown in the audit log");

#if defined(__aarch64__)
static inline u32 avc_spoof_get_arg(struct pt_regs *regs, int idx)
{
	return (u32)regs->regs[idx];
}

static inline void avc_spoof_set_arg(struct pt_regs *regs, int idx, u32 val)
{
	regs->regs[idx] = val;
}
#elif defined(__x86_64__)
static inline u32 avc_spoof_get_arg(struct pt_regs *regs, int idx)
{
	switch (idx) {
	case 0:
		return (u32)regs->di;
	case 1:
		return (u32)regs->si;
	case 2:
		return (u32)regs->dx;
	default:
		return 0;
	}
}

static inline void avc_spoof_set_arg(struct pt_regs *regs, int idx, u32 val)
{
	switch (idx) {
	case 0:
		regs->di = val;
		break;
	case 1:
		regs->si = val;
		break;
	case 2:
		regs->dx = val;
		break;
	default:
		break;
	}
}
#else
static inline u32 avc_spoof_get_arg(struct pt_regs *regs, int idx)
{
	return 0;
}

static inline void avc_spoof_set_arg(struct pt_regs *regs, int idx, u32 val)
{
}
#endif

/*
 * slow_avc_audit() parameter layout:
 *   kernel >= 6.4: slow_avc_audit(ssid, tsid, tclass, requested, audited, denied, result, a)
 *   kernel <  6.4: slow_avc_audit(state, ssid, tsid, tclass, ...)  (state added in 4.14)
 */
#if LINUX_VERSION_CODE >= KERNEL_VERSION(6, 4, 0)
#define AVC_SPOOF_ARG_SSID 0
#define AVC_SPOOF_ARG_TSID 1
#elif LINUX_VERSION_CODE >= KERNEL_VERSION(4, 14, 0)
#define AVC_SPOOF_ARG_SSID 1
#define AVC_SPOOF_ARG_TSID 2
#else
#define AVC_SPOOF_ARG_SSID 0
#define AVC_SPOOF_ARG_TSID 1
#endif

static int avc_spoof_pre_handler(struct kprobe *p, struct pt_regs *regs)
{
	u32 ssid, tsid;

	if (!READ_ONCE(enabled) || !smp_load_acquire(&sids_ready))
		return 0;
	if (READ_ONCE(ignore_uid0) && current_uid().val == 0)
		return 0;

	ssid = avc_spoof_get_arg(regs, AVC_SPOOF_ARG_SSID);
	tsid = avc_spoof_get_arg(regs, AVC_SPOOF_ARG_TSID);

	if (READ_ONCE(spoof_source) && ssid == src_sid)
		avc_spoof_set_arg(regs, AVC_SPOOF_ARG_SSID, dst_sid);
	if (READ_ONCE(spoof_target) && tsid == src_sid)
		avc_spoof_set_arg(regs, AVC_SPOOF_ARG_TSID, dst_sid);

	return 0;
}

static struct kprobe avc_spoof_kp = {
	.symbol_name = "slow_avc_audit",
	.pre_handler = avc_spoof_pre_handler,
};

static int __init avc_spoof_init(void)
{
	int ret;

	ret = register_kprobe(&avc_spoof_kp);
	if (ret) {
		pr_err("avc_spoof: failed to probe slow_avc_audit: %d\n", ret);
		return ret;
	}

	if (enabled)
		avc_spoof_resolve_sids();

	pr_info("avc_spoof: loaded, hook=%px, enabled=%d\n",
		avc_spoof_kp.addr, enabled);
	return 0;
}

static void __exit avc_spoof_exit(void)
{
	unregister_kprobe(&avc_spoof_kp);
	pr_info("avc_spoof: unloaded\n");
}

module_init(avc_spoof_init);
module_exit(avc_spoof_exit);

MODULE_LICENSE("GPL");
MODULE_DESCRIPTION("Disguise SELinux AVC audit records of a domain as priv_app");
MODULE_AUTHOR("SHuiTU68");
MODULE_VERSION("1.0");
