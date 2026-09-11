// overlay_hide.c - Magisk OverlayFS mount backend companion kernel module
//
// Provides the kernel side of Magisk's OverlayFS (VFS) module mounting:
//
//  1. statfs f_type spoofing
//     Magisk's userspace daemon records the real filesystem magic of every
//     read-only partition (via "record <path>") BEFORE mounting the overlay,
//     then asks us to rewrite the overlay superblock's s_magic with the
//     recorded value (via "apply <path>") AFTER the overlay is mounted.
//     statfs()/statvfs() on overlaid paths therefore keeps reporting the
//     underlying ext4/f2fs/erofs magic instead of OVERLAYFS_SUPER_MAGIC.
//
//  2. mount entry hiding
//     The seq_file show callbacks of /proc/*/mounts (mounts_op),
//     /proc/*/mountinfo (mountinfo_op) and /proc/*/mountstats (mountstats_op)
//     are wrapped; every output line that mentions the randomized staging
//     directory (e.g. /mnt/vendor/my_ab12cd, communicated via "hide <marker>")
//     is removed from the output. This covers the staging tmpfs itself as well
//     as the overlay mounts whose lowerdir=/upperdir=/workdir= options point
//     into the staging directory.
//
// Control interface: /proc/ovl_hide (write-only, CAP_SYS_ADMIN):
//   hide <marker>   set the string used for mount entry filtering
//   unhide          disable mount entry filtering
//   record <path>   remember statfs f_type of <path>
//   apply <path>    if <path> resolves to an overlay superblock, rewrite its
//                   s_magic with the value recorded for <path>
//
// Anti side-channel notes (vs. the previous kprobe based design):
//   * No kprobe is registered at any point. Symbol resolution is done with
//     kallsyms_on_each_symbol(), which iterates the kernel symbol table
//     without ever installing a breakpoint (kprobes leave an observable int3 /
//     brk instruction at the probed address that root/hook detectors scan for).
//   * The seq_operations.show callbacks are intercepted with the kernel's own
//     dynamic ftrace infrastructure instead of overwriting the .rodata function
//     pointer with set_memory_rw/ro. ftrace is a first-class, widely used
//     kernel mechanism; the only modification it performs is the standard
//     fentry nop -> jump site in .text, which is far less indicative of a
//     "rootkit" than hand-patched read-only data.
//
// Build against the matching GKI kernel tree (see native/lkm/Makefile).

#define pr_fmt(fmt) "ovl_hide: " fmt

#include <linux/module.h>
#include <linux/kernel.h>
#include <linux/init.h>
#include <linux/fs.h>
#include <linux/uaccess.h>
#include <linux/proc_fs.h>
#include <linux/seq_file.h>
#include <linux/mm.h>
#include <linux/namei.h>
#include <linux/path.h>
#include <linux/statfs.h>
#include <linux/kallsyms.h>
#include <linux/ftrace.h>
#include <linux/ftrace_regs.h>
#include <linux/capability.h>
#include <linux/slab.h>
#include <linux/smp.h>
#include <linux/string.h>

MODULE_LICENSE("GPL");
MODULE_AUTHOR("SHuiTU68");
MODULE_DESCRIPTION("Magisk OverlayFS backend: statfs f_type spoofing and mount entry hiding (ftrace based)");

#define MAX_RECORDS	16
#define MAX_PATH	128
#define MAX_MARKER	64
#define MAX_TARGETS	3

struct fs_record {
	char path[MAX_PATH];
	long magic;
};

static struct fs_record records[MAX_RECORDS];
static int record_count;

static char marker[MAX_MARKER + 1];
static int marker_len;

// Per intercepted seq_operations: the real .show (also the ftrace target
// address) and our wrapper that runs in its place.
struct seq_target {
	int (*orig_show)(struct seq_file *, void *);
	int (*wrapper)(struct seq_file *, void *);
	struct ftrace_ops ops;
};
static struct seq_target targets[MAX_TARGETS];
static int ntargets;

static const char *ops_names[MAX_TARGETS] = {
	"mounts_op",
	"mountinfo_op",
	"mountstats_op",
};

// Per-CPU recursion guard. When our ftrace handler redirects execution into a
// wrapper, the wrapper calls the original .show, which re-enters the same
// ftrace hook; the guard makes the handler a no-op on that re-entry so the
// original function executes normally.
static DEFINE_PER_CPU(bool, ovl_in_hook);

// Remove every output line that mentions the staging marker. seq_file may
// accumulate several records in m->buf before flushing, so scan line by line.
static void filter_seq(struct seq_file *m)
{
	char *buf = m->buf;
	size_t count = m->count;
	size_t start = 0;

	if (!buf || count == 0 || marker_len == 0)
		return;

	while (start < count) {
		char *nl = memchr(buf + start, '\n', count - start);
		size_t end = nl ? (size_t)(nl - buf) + 1 : count;
		bool hit = false;
		size_t i;

		for (i = start; i + marker_len <= end; i++) {
			if (buf[i] == marker[0] &&
			    memcmp(buf + i, marker, marker_len) == 0) {
				hit = true;
				break;
			}
		}

		if (hit) {
			memmove(buf + start, buf + end, count - end);
			count -= (end - start);
			// the next line has moved into place, do not advance
		} else {
			start = end;
		}
	}

	if (count != m->count) {
		m->count = count;
		if (count < m->size)
			buf[count] = '\0';
	}
}

static int ovl_show_0(struct seq_file *m, void *v);
static int ovl_show_1(struct seq_file *m, void *v);
static int ovl_show_2(struct seq_file *m, void *v);

static int (*wrappers[MAX_TARGETS])(struct seq_file *, void *) = {
	ovl_show_0, ovl_show_1, ovl_show_2,
};

static void ovl_ftrace_handler(unsigned long ip, unsigned long parent_ip,
			       struct ftrace_ops *ops, struct ftrace_regs *fregs)
{
	struct pt_regs *regs = ftrace_get_regs(fregs);
	struct seq_target *t;

	if (!regs)
		return;
	if (*this_cpu_ptr(&ovl_in_hook))
		return; // already inside a wrapper, let the original run

	t = container_of(ops, struct seq_target, ops);
	regs->ip = (unsigned long)t->wrapper;
}

#define DEFINE_WRAPPER(n)						\
static int ovl_show_##n(struct seq_file *m, void *v)			\
{									\
	int ret;							\
	*this_cpu_ptr(&ovl_in_hook) = true;				\
	ret = targets[n].orig_show(m, v);				\
	*this_cpu_ptr(&ovl_in_hook) = false;				\
	if (ret == 0)							\
		filter_seq(m);						\
	return ret;							\
}

DEFINE_WRAPPER(0)
DEFINE_WRAPPER(1)
DEFINE_WRAPPER(2)

// Resolve the .show callback of each target seq_operations via the kernel
// symbol table. No kprobe / breakpoint is involved.
static int find_show_symbols(void *data, const char *name,
			     struct module *mod, unsigned long addr)
{
	int i;

	if (mod) // only care about symbols in the core kernel image
		return 0;

	for (i = 0; i < MAX_TARGETS; i++) {
		if (strcmp(name, ops_names[i]) == 0) {
			struct seq_operations *ops = (struct seq_operations *)addr;
			if (ops->show) {
				targets[i].orig_show = ops->show;
				pr_info("resolved %s -> show=%ps\n", name,
					ops->show);
			} else {
				pr_info("%s has no show callback\n", name);
			}
			break;
		}
	}
	return 0;
}

static int hook_one(struct seq_target *t)
{
	int ret;

	if (!t->orig_show)
		return -ENOENT;

	memset(&t->ops, 0, sizeof(t->ops));
	t->ops.func = ovl_ftrace_handler;
	t->ops.flags = FTRACE_OPS_FL_SAVE_REGS | FTRACE_OPS_FL_IPMODIFY |
		       FTRACE_OPS_FL_RECURSION_SAFE;

	ret = ftrace_set_filter_ip(&t->ops, (unsigned long)t->orig_show, 0, 0);
	if (ret) {
		pr_warn("ftrace_set_filter_ip failed (%d)\n", ret);
		return ret;
	}
	ret = register_ftrace_function(&t->ops);
	if (ret) {
		pr_warn("register_ftrace_function failed (%d)\n", ret);
		return ret;
	}
	return 0;
}

static void unhook_one(struct seq_target *t)
{
	if (!t->orig_show)
		return;
	unregister_ftrace_function(&t->ops);
}

static int hook_seq_ops(void)
{
	int i;

	for (i = 0; i < MAX_TARGETS; i++) {
		targets[i].wrapper = wrappers[i];
		if (hook_one(&targets[i]) == 0)
			ntargets++;
	}
	return ntargets > 0 ? 0 : -ENOENT;
}

static void unhook_seq_ops(void)
{
	int i;

	for (i = 0; i < ntargets; i++)
		unhook_one(&targets[i]);
	ntargets = 0;
}

static int do_record(const char *path)
{
	struct path p;
	struct kstatfs ks;
	int ret;

	ret = kern_path(path, 0, &p);
	if (ret)
		return ret;
	ret = vfs_statfs(&p, &ks);
	if (!ret && record_count < MAX_RECORDS) {
		struct fs_record *r = &records[record_count++];

		strscpy(r->path, path, MAX_PATH);
		r->magic = ks.f_type;
		pr_info("recorded %s f_type=%lx\n", path, r->magic);
	}
	path_put(&p);
	return ret;
}

static int do_apply(const char *path)
{
	struct path p;
	struct super_block *sb;
	int i, ret;

	ret = kern_path(path, 0, &p);
	if (ret)
		return ret;
	sb = p.dentry->d_sb;
	if (!sb->s_type || strcmp(sb->s_type->name, "overlay") != 0) {
		path_put(&p);
		return -EINVAL;
	}
	for (i = 0; i < record_count; i++) {
		if (strcmp(records[i].path, path) == 0) {
			sb->s_magic = records[i].magic;
			pr_info("%s s_magic -> %lx\n", path, sb->s_magic);
			break;
		}
	}
	path_put(&p);
	return 0;
}

static ssize_t ctl_write(struct file *file, const char __user *ubuf,
			 size_t len, loff_t *ppos)
{
	char kbuf[256];
	size_t n = min(len, sizeof(kbuf) - 1);
	char *cmd, *arg;

	if (!capable(CAP_SYS_ADMIN))
		return -EPERM;
	if (copy_from_user(kbuf, ubuf, n))
		return -EFAULT;
	kbuf[n] = '\0';
	while (n > 0 && (kbuf[n - 1] == '\n' || kbuf[n - 1] == '\r'))
		kbuf[--n] = '\0';

	cmd = kbuf;
	arg = strchr(kbuf, ' ');
	if (arg)
		*arg++ = '\0';

	if (strcmp(cmd, "hide") == 0 && arg) {
		marker_len = strlen(arg);
		if (marker_len > MAX_MARKER)
			marker_len = MAX_MARKER;
		memcpy(marker, arg, marker_len);
		marker[marker_len] = '\0';
		pr_info("hiding entries containing '%s'\n", marker);
	} else if (strcmp(cmd, "unhide") == 0) {
		marker_len = 0;
		pr_info("mount entry hiding disabled\n");
	} else if (strcmp(cmd, "record") == 0 && arg) {
		do_record(arg);
	} else if (strcmp(cmd, "apply") == 0 && arg) {
		do_apply(arg);
	}

	return len;
}

static const struct proc_ops ctl_ops = {
	.proc_write	= ctl_write,
};

static int __init ovl_hide_init(void)
{
	int ret;

	kallsyms_on_each_symbol(find_show_symbols, NULL);

	if (hook_seq_ops()) {
		pr_warn("no seq_operations hooked; mount entries stay visible\n");
	} else {
		pr_info("hooked %d seq_operations via ftrace\n", ntargets);
	}

	if (!proc_create("ovl_hide", 0200, NULL, &ctl_ops)) {
		unhook_seq_ops();
		return -ENOMEM;
	}

	pr_info("loaded (ftrace based)\n");
	return 0;
}

static void __exit ovl_hide_exit(void)
{
	unhook_seq_ops();
	remove_proc_entry("ovl_hide", NULL);
	pr_info("unloaded\n");
}

module_init(ovl_hide_init);
module_exit(ovl_hide_exit);
