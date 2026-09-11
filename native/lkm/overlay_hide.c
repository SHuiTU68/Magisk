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
// Symbols that are not exported to modules (kallsyms_lookup_name,
// set_memory_rw/ro) are resolved through a kprobe on kallsyms_lookup_name. If
// kprobes are unavailable the module fails to load and Magisk's userspace
// falls back to Magic Mount. vfs_statfs and kern_path are exported symbols.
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
#include <linux/kprobes.h>
#include <linux/capability.h>
#include <linux/string.h>

MODULE_LICENSE("GPL");
MODULE_AUTHOR("SHuiTU68");
MODULE_DESCRIPTION("Magisk OverlayFS backend: statfs f_type spoofing and mount entry hiding");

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

static unsigned long (*kln)(const char *name);
static int (*set_memory_rw_p)(unsigned long addr, int numpages);
static int (*set_memory_ro_p)(unsigned long addr, int numpages);

static unsigned long start_rodata;
static unsigned long end_rodata;

struct seq_target {
	struct seq_operations *ops;
	int (*orig_show)(struct seq_file *, void *);
	bool was_rodata;
};

static struct seq_target targets[MAX_TARGETS];
static int ntargets;

static const char *ops_names[MAX_TARGETS] = {
	"mounts_op",
	"mountinfo_op",
	"mountstats_op",
};

static bool addr_is_rodata(unsigned long addr)
{
	return start_rodata && end_rodata && addr >= start_rodata && addr < end_rodata;
}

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

#define WRAPPER(n)							\
static int ovl_show_##n(struct seq_file *m, void *v)			\
{									\
	int ret = targets[n].orig_show(m, v);				\
	if (ret == 0)							\
		filter_seq(m);						\
	return ret;							\
}

WRAPPER(0)
WRAPPER(1)
WRAPPER(2)

static int (*wrappers[MAX_TARGETS])(struct seq_file *, void *) = {
	ovl_show_0, ovl_show_1, ovl_show_2,
};

// Swap ops->show with our wrapper. The seq_operations structs may live in
// .rodata (const) depending on kernel version: only then toggle the page
// permissions, and restore them right after. Writing through a .data pointer
// needs no permission change, and marking .data read-only would corrupt
// unrelated kernel state.
static int patch_one(struct seq_target *t, const char *name)
{
	unsigned long addr;
	struct seq_operations *ops;

	addr = kln(name);
	if (!addr) {
		pr_info("symbol %s not found, skipping\n", name);
		return -ENOENT;
	}
	ops = (struct seq_operations *)addr;
	if (!ops->show) {
		pr_info("%s has no show callback\n", name);
		return -EINVAL;
	}

	t->ops = ops;
	t->orig_show = ops->show;
	t->was_rodata = addr_is_rodata((unsigned long)&ops->show);

	if (t->was_rodata)
		set_memory_rw_p((unsigned long)&ops->show, 1);
	ops->show = wrappers[ntargets];
	if (t->was_rodata)
		set_memory_ro_p((unsigned long)&ops->show, 1);

	pr_info("hooked %s%s\n", name, t->was_rodata ? " (rodata)" : "");
	return 0;
}

static void unpatch_one(struct seq_target *t)
{
	if (!t->ops)
		return;
	if (t->was_rodata)
		set_memory_rw_p((unsigned long)&t->ops->show, 1);
	t->ops->show = t->orig_show;
	if (t->was_rodata)
		set_memory_ro_p((unsigned long)&t->ops->show, 1);
}

static int patch_seq_ops(void)
{
	int i;

	for (i = 0; i < MAX_TARGETS; i++) {
		if (patch_one(&targets[i], ops_names[i]) == 0)
			ntargets++;
	}
	return ntargets > 0 ? 0 : -ENOENT;
}

static void unpatch_seq_ops(void)
{
	int i;

	for (i = 0; i < ntargets; i++)
		unpatch_one(&targets[i]);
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
	struct kprobe kp = {
		.symbol_name = "kallsyms_lookup_name",
	};
	int ret;

	ret = register_kprobe(&kp);
	if (ret < 0) {
		pr_err("kprobe on kallsyms_lookup_name failed: %d\n", ret);
		return ret;
	}
	kln = (unsigned long (*)(const char *name))kp.addr;
	unregister_kprobe(&kp);
	if (!kln)
		return -ENOENT;

	set_memory_rw_p = (int (*)(unsigned long, int))kln("set_memory_rw");
	set_memory_ro_p = (int (*)(unsigned long, int))kln("set_memory_ro");
	start_rodata = kln("__start_rodata");
	end_rodata = kln("__end_rodata");
	if (!set_memory_rw_p || !set_memory_ro_p) {
		pr_err("set_memory_rw/ro unavailable\n");
		return -ENOENT;
	}

	ret = patch_seq_ops();
	if (ret)
		pr_warn("no seq_operations hooked; mount entries stay visible\n");

	if (!proc_create("ovl_hide", 0200, NULL, &ctl_ops)) {
		unpatch_seq_ops();
		return -ENOMEM;
	}

	pr_info("loaded\n");
	return 0;
}

static void __exit ovl_hide_exit(void)
{
	unpatch_seq_ops();
	remove_proc_entry("ovl_hide", NULL);
	pr_info("unloaded\n");
}

module_init(ovl_hide_init);
module_exit(ovl_hide_exit);
