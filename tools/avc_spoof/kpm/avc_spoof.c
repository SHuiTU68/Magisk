// SPDX-License-Identifier: GPL-2.0-only
/*
 * avc_spoof KPM - disguise SELinux AVC denial records as another domain.
 *
 * Hooks slow_avc_audit() through KernelPatch-Next and rewrites the
 * ssid/tsid arguments when they match the Magisk domain, so audit records
 * display an ordinary app domain instead. Access checks and the SELinux
 * policy itself are left untouched.
 */

#include <compiler.h>
#include <kpmodule.h>
#include <hook.h>
#include <kallsyms.h>
#include <kputils.h>
#include <linux/printk.h>

KPM_NAME("avc-spoof");
KPM_VERSION("1.0.0");
KPM_LICENSE("GPL v2");
KPM_AUTHOR("Magisk");
KPM_DESCRIPTION("Disguise SELinux AVC audit records from the Magisk domain");

#define DEFAULT_SRC "u:r:magisk:s0"
#define DEFAULT_DST "u:r:priv_app:s0:c512,c768"

static unsigned long slow_avc_audit_addr;
static int (*secctx_to_secid_fn)(const char *secctx, unsigned int len, unsigned int *secid);
static unsigned int src_sid;
static unsigned int dst_sid;
static volatile int sids_ready;
static volatile int enabled = 1;

static int resolve_sids(void)
{
    if (sids_ready)
        return 0;
    if (!secctx_to_secid_fn)
        return -1;
    if (secctx_to_secid_fn(DEFAULT_SRC, sizeof(DEFAULT_SRC) - 1, &src_sid))
        return -1;
    if (secctx_to_secid_fn(DEFAULT_DST, sizeof(DEFAULT_DST) - 1, &dst_sid))
        return -1;
    sids_ready = 1;
    return 0;
}

static void before_slow_avc_audit(hook_fargs9_t *args, void *udata)
{
    unsigned int ssid;
    unsigned int tsid;
    (void)udata;
    if (!sids_ready || !enabled)
        return;
    ssid = (unsigned int)args->arg1;
    tsid = (unsigned int)args->arg2;
    if (ssid == src_sid)
        args->arg1 = dst_sid;
    if (tsid == src_sid)
        args->arg2 = dst_sid;
}

static long avc_spoof_init(const char *args, const char *event, void *__user reserved)
{
    hook_err_t err;
    (void)args;
    (void)event;
    (void)reserved;

    slow_avc_audit_addr = kallsyms_lookup_name("slow_avc_audit");
    if (!slow_avc_audit_addr)
        return -1;
    secctx_to_secid_fn =
        (int (*)(const char *, unsigned int, unsigned int *))kallsyms_lookup_name(
            "security_secctx_to_secid");
    if (!secctx_to_secid_fn)
        return -1;
    if (resolve_sids())
        return -1;
    err = hook_wrap9((void *)slow_avc_audit_addr, before_slow_avc_audit, 0, 0);
    if (err != HOOK_NO_ERR)
        return -1;
    return 0;
}

static long avc_spoof_ctl0(const char *args, char *__user out_msg, int outlen)
{
    const char *msg;
    if (args && args[0] != '\0') {
        if (args[0] == '0' || args[0] == 'o' || args[0] == 'O')
            enabled = 0;
        else if (args[0] == '1' || args[0] == 'n' || args[0] == 'N')
            enabled = 1;
    }
    msg = enabled ? "enabled" : "disabled";
    if (out_msg && outlen > 0) {
        int n = 0;
        while (msg[n] && n < outlen)
            n++;
        if (n < outlen)
            n++;
        compat_copy_to_user(out_msg, (void *)msg, n);
    }
    return enabled;
}

static long avc_spoof_exit(void *__user reserved)
{
    (void)reserved;
    if (slow_avc_audit_addr)
        hook_unwrap((void *)slow_avc_audit_addr, (void *)before_slow_avc_audit, 0);
    return 0;
}

KPM_INIT(avc_spoof_init);
KPM_CTL0(avc_spoof_ctl0);
KPM_EXIT(avc_spoof_exit);
