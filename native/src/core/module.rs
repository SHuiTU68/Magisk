use crate::consts::{MODULEROOT, MODULEUPGRADE, intl_path, intlroot};
use crate::daemon::MagiskD;
use crate::ffi::{ModuleInfo, exec_module_scripts, exec_script, get_magisk_tmp};
use crate::mount::{get_hide_paths_rs, is_exposed_mount, setup_module_mount};
use crate::resetprop::load_prop_file;
use base::{
    DirEntry, Directory, FsPathBuilder, LoggedResult, MountInfo, OsResult, ResultExt,
    SilentLogExt, Utf8CStr, Utf8CStrBuf, Utf8CString, WalkResult, clone_attr, cstr, debug, error,
    info, libc, parse_mount_info, raw_cstr, warn,
};
use nix::fcntl::OFlag;
use nix::mount::MsFlags;
use nix::unistd::UnlinkatFlags;
use std::collections::{BTreeMap, BTreeSet};
use std::os::fd::{AsRawFd, IntoRawFd};
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};

const MAGISK_BIN_INJECT_PARTITIONS: [&Utf8CStr; 4] = [
    cstr!("/system/"),
    cstr!("/vendor/"),
    cstr!("/product/"),
    cstr!("/system_ext/"),
];

const SECONDARY_READ_ONLY_PARTITIONS: [&Utf8CStr; 3] =
    [cstr!("/vendor"), cstr!("/product"), cstr!("/system_ext")];

type FsNodeMap = BTreeMap<String, FsNode>;

macro_rules! module_log {
    ($($args:tt)+) => {
        debug!("{:8}: {} <- {}", $($args)+)
    }
}

#[allow(unused_variables)]
fn bind_mount(reason: &str, src: &Utf8CStr, dest: &Utf8CStr, rec: bool) {
    module_log!(reason, dest, src);
    // Ignore any kind of error here. If a single bind mount fails due to selinux permissions or
    // kernel limitations, don't let it break module mount entirely.
    src.bind_mount_to(dest, rec).log_ok();
    dest.remount_mount_point_flags(MsFlags::MS_RDONLY).log_ok();
}

fn mount_dummy<'a>(
    reason: &str,
    src: &Utf8CStr,
    dest: &'a Utf8CStr,
    is_dir: bool,
) -> OsResult<'a, ()> {
    if is_dir {
        dest.mkdir(0o000)?;
    } else {
        dest.create(OFlag::O_CREAT | OFlag::O_RDONLY | OFlag::O_CLOEXEC, 0o000)?;
    }
    bind_mount(reason, src, dest, false);
    Ok(())
}

// File path that act like a stack, popping out the last element
// automatically when out of scope. Using Rust's lifetime mechanism,
// we can ensure the buffer will never be incorrectly copied or modified.
// After calling append or reborrow, the mutable reference's lifetime is
// "transferred" to the returned object, and the compiler will guarantee
// that the original mutable reference can only be reused if and only if
// the newly created instance is destroyed.
struct PathTracker<'a> {
    path: &'a mut dyn Utf8CStrBuf,
    len: usize,
}

impl PathTracker<'_> {
    fn from<'a>(path: &'a mut dyn Utf8CStrBuf) -> PathTracker<'a> {
        let len = path.len();
        PathTracker { path, len }
    }

    fn append(&mut self, name: &str) -> PathTracker<'_> {
        let len = self.path.len();
        self.path.append_path(name);
        PathTracker {
            path: self.path,
            len,
        }
    }

    fn reborrow(&mut self) -> PathTracker<'_> {
        Self::from(self.path)
    }
}

impl Drop for PathTracker<'_> {
    // Revert back to the original state after finish using the buffer
    fn drop(&mut self) {
        self.path.truncate(self.len);
    }
}

// The comments for this struct assume real = "/system/bin"
struct ModulePaths<'a> {
    real: PathTracker<'a>,
    module: PathTracker<'a>,
    module_mnt: PathTracker<'a>,
}

impl ModulePaths<'_> {
    fn new<'a>(
        real: &'a mut dyn Utf8CStrBuf,
        module: &'a mut dyn Utf8CStrBuf,
        module_mnt: &'a mut dyn Utf8CStrBuf,
    ) -> ModulePaths<'a> {
        real.append_path("/");
        module.append_path(MODULEROOT);
        module_mnt
            .append_path(get_magisk_tmp())
            .append_path(intl_path("modules"));
        ModulePaths {
            real: PathTracker::from(real),
            module: PathTracker::from(module),
            module_mnt: PathTracker::from(module_mnt),
        }
    }

    fn from_roots<'a>(
        real: &'a mut dyn Utf8CStrBuf,
        module: &'a mut dyn Utf8CStrBuf,
        module_mnt: &'a mut dyn Utf8CStrBuf,
    ) -> ModulePaths<'a> {
        ModulePaths {
            real: PathTracker::from(real),
            module: PathTracker::from(module),
            module_mnt: PathTracker::from(module_mnt),
        }
    }

    fn set_module(&mut self, module: &str) -> ModulePaths<'_> {
        ModulePaths {
            real: self.real.reborrow(),
            module: self.module.append(module),
            module_mnt: self.module_mnt.append(module),
        }
    }

    fn append(&mut self, name: &str) -> ModulePaths<'_> {
        ModulePaths {
            real: self.real.append(name),
            module: self.module.append(name),
            module_mnt: self.module_mnt.append(name),
        }
    }

    // Returns "/system/bin"
    fn real(&self) -> &Utf8CStr {
        self.real.path
    }

    // Returns "/data/adb/modules/{module}/system/bin"
    fn module(&self) -> &Utf8CStr {
        self.module.path
    }

    // Returns "$MAGISK_TMP/<random>/modules/{module}/system/bin"
    fn module_mnt(&self) -> &Utf8CStr {
        self.module_mnt.path
    }
}

// The comments for this struct assume real = "/system/bin"
struct MountPaths<'a> {
    real: PathTracker<'a>,
    worker: PathTracker<'a>,
}

impl MountPaths<'_> {
    fn new<'a>(real: &'a mut dyn Utf8CStrBuf, worker: &'a mut dyn Utf8CStrBuf) -> MountPaths<'a> {
        real.append_path("/");
        worker.append_path(get_magisk_tmp()).append_path(intl_path("worker"));
        MountPaths {
            real: PathTracker::from(real),
            worker: PathTracker::from(worker),
        }
    }

    fn append(&mut self, name: &str) -> MountPaths<'_> {
        MountPaths {
            real: self.real.append(name),
            worker: self.worker.append(name),
        }
    }

    fn reborrow(&mut self) -> MountPaths<'_> {
        MountPaths {
            real: self.real.reborrow(),
            worker: self.worker.reborrow(),
        }
    }

    // Returns "/system/bin"
    fn real(&self) -> &Utf8CStr {
        self.real.path
    }

    // Returns "$MAGISK_TMP/<random>/worker/system/bin"
    fn worker(&self) -> &Utf8CStr {
        self.worker.path
    }
}

enum FsNode {
    Directory {
        children: FsNodeMap,
        /// Module directories backing this directory layer, in precedence order.
        layers: Vec<Utf8CString>,
    },
    File { src: Utf8CString },
    Symlink { target: Utf8CString },
    MagiskLink,
    Whiteout,
}

impl FsNode {
    fn new_dir() -> FsNode {
        FsNode::Directory {
            children: BTreeMap::new(),
            layers: Vec::new(),
        }
    }

    fn collect(&mut self, mut paths: ModulePaths) -> LoggedResult<()> {
        let FsNode::Directory { children, layers } = self else {
            return Ok(());
        };
        layers.push(paths.module().to_owned());
        let mut dir = Directory::open(paths.module())?;
        let is_system_root = paths.real().as_str() == "/system";

        while let Some(entry) = dir.read()? {
            let entry_paths = paths.append(entry.name());
            let path = entry_paths.module();
            if entry.is_dir() {
                let node = children
                    .entry(entry.name().to_string())
                    .or_insert_with(FsNode::new_dir);
                node.collect(entry_paths)?;
            } else if entry.is_symlink() {
                // Read the link and store its target
                let mut link = cstr::buf::default();
                path.read_link(&mut link)?;

                // Modules commonly expose secondary partitions as symlinks, e.g.
                // "system/product -> ../product" or "system/vendor -> ../vendor".
                // Follow these partition links and collect the target directory so
                // the module files are mounted to the real partition path (/product,
                // /vendor, /system_ext). Without this, the partition subtree would be
                // treated as a plain symlink node and skipped during commit.
                let name = entry.name();
                if is_system_root
                    && SECONDARY_READ_ONLY_PARTITIONS
                        .iter()
                        .any(|p| p.trim_start_matches('/') == name)
                {
                    let mut module_target = cstr::buf::default();
                    let mut mnt_target = cstr::buf::default();
                    let mut real_target = cstr::buf::default();
                    let mut resolved = false;
                    if let Some(parent) = entry_paths.module().parent_dir()
                        && let Some(mnt_parent) = entry_paths.module_mnt().parent_dir()
                    {
                        module_target.append_path(parent).append_path(link.as_str());
                        mnt_target.append_path(mnt_parent).append_path(link.as_str());
                        real_target.append_path("/").append_path(name);
                        if module_target
                            .get_attr()
                            .map(|attr| attr.is_dir())
                            .unwrap_or(false)
                            && mnt_target
                                .get_attr()
                                .map(|attr| attr.is_dir())
                                .unwrap_or(false)
                        {
                            let resolved_paths = ModulePaths::from_roots(
                                &mut real_target,
                                &mut module_target,
                                &mut mnt_target,
                            );
                            let node = children
                                .entry(name.to_string())
                                .or_insert_with(FsNode::new_dir);
                            if !matches!(node, FsNode::Directory { .. }) {
                                *node = FsNode::new_dir();
                            }
                            node.collect(resolved_paths)?;
                            resolved = true;
                        }
                    }
                    if resolved {
                        continue;
                    }
                }

                children
                    .entry(entry.name().to_string())
                    .or_insert_with(|| FsNode::Symlink {
                        target: link.to_owned(),
                    });
            } else {
                if entry.is_char_device() {
                    let attr = path.get_attr()?;
                    if attr.is_whiteout() {
                        children
                            .entry(entry.name().to_string())
                            .or_insert_with(|| FsNode::Whiteout);
                        continue;
                    }
                }
                if entry_paths.real().exists() {
                    clone_attr(entry_paths.real(), path)?;
                }
                children
                    .entry(entry.name().to_string())
                    .or_insert_with(|| FsNode::File {
                        // Make sure to mount from module_mnt, not module
                        src: entry_paths.module_mnt().to_owned(),
                    });
            }
        }

        Ok(())
    }

    // The parent node has to be tmpfs if:
    // - Target does not exist
    // - Source or target is a symlink (since we cannot bind mount symlink)
    // - Source is whiteout (used for removal)
    fn parent_should_be_tmpfs(&self, target_path: &Utf8CStr) -> bool {
        match self {
            FsNode::Directory { .. } | FsNode::File { .. } => {
                if let Ok(attr) = target_path.get_attr() {
                    attr.is_symlink()
                } else {
                    true
                }
            }
            _ => true,
        }
    }

    fn children(&mut self) -> Option<&mut FsNodeMap> {
        match self {
            FsNode::Directory { children, .. } => Some(children),
            _ => None,
        }
    }

    fn commit(&mut self, mut path: MountPaths, is_root_dir: bool) -> LoggedResult<()> {
        match self {
            FsNode::Directory { children, .. } => {
                let mut is_tmpfs = false;

                // First determine whether tmpfs is required
                children.retain(|name, node| {
                    if name == ".replace" {
                        return if is_root_dir {
                            warn!("Unable to replace '{}', ignore request", path.real());
                            false
                        } else {
                            is_tmpfs = true;
                            true
                        };
                    }

                    let path = path.append(name);
                    if node.parent_should_be_tmpfs(path.real()) {
                        if is_root_dir {
                            // Ignore the unsupported child node
                            warn!("Unable to add '{}', skipped", path.real());
                            return false;
                        }
                        is_tmpfs = true;
                    }
                    true
                });

                if is_tmpfs {
                    self.commit_tmpfs(path.reborrow())?;
                    // Transitioning from non-tmpfs to tmpfs, we need to actually mount the
                    // worker dir to dest after all children are committed.
                    bind_mount("move", path.worker(), path.real(), true);
                } else {
                    for (name, node) in children {
                        let path = path.append(name);
                        node.commit(path, false)?;
                    }
                }
            }
            FsNode::File { src } => {
                bind_mount("mount", src, path.real(), false);
            }
            _ => {
                error!("Unable to handle '{}': parent should be tmpfs", path.real());
            }
        }

        Ok(())
    }

    fn commit_tmpfs(&mut self, mut path: MountPaths) -> LoggedResult<()> {
        match self {
            FsNode::Directory { children, .. } => {
                path.worker().mkdirs(0o000)?;
                if path.real().exists() {
                    clone_attr(path.real(), path.worker())?;
                } else if let Some(p) = path.worker().parent_dir() {
                    let parent = Utf8CString::from(p);
                    clone_attr(&parent, path.worker())?;
                }

                // Check whether a file named '.replace' exists
                if let Some(FsNode::File { src }) = children.remove(".replace")
                    && let Some(replace_dir) = src.parent_dir()
                {
                    for (name, node) in children {
                        let path = path.append(name);
                        match node {
                            FsNode::Directory { .. } => {
                                // For replace, we don't need to traverse any deeper for mirroring.
                                // We can simply just bind mount the module dir to worker dir.
                                let src = Utf8CString::from(replace_dir).join_path(name);
                                mount_dummy("mount", &src, path.worker(), true)?;
                            }
                            _ => node.commit_tmpfs(path)?,
                        }
                    }

                    // If performing replace, we skip mirroring
                    return Ok(());
                }

                // Traverse the real directory and mount mirror files
                if let Ok(mut dir) = Directory::open(path.real()) {
                    while let Ok(Some(entry)) = dir.read() {
                        if children.contains_key(entry.name().as_str()) {
                            // Should not be mirrored, next
                            continue;
                        }

                        let path = path.append(entry.name());

                        if entry.is_dir() {
                            // At the first glance, it looks like we can directly mount the
                            // real dir to worker dir as mirror. However, this should NOT be done,
                            // because init will track these mounts with dev.mnt, causing issues.
                            // We unfortunately have to traverse recursively for mirroring.
                            FsNode::new_dir().commit_tmpfs(path)?;
                        } else if entry.is_symlink() {
                            let mut link = cstr::buf::default();
                            entry.read_link(&mut link).log_ok();
                            FsNode::Symlink {
                                target: link.to_owned(),
                            }
                            .commit_tmpfs(path)?;
                        } else {
                            // Mount the mirror file
                            mount_dummy("mirror", path.real(), path.worker(), false)?;
                        }
                    }
                }

                // Finally, commit children
                for (name, node) in children {
                    let path = path.append(name);
                    node.commit_tmpfs(path)?;
                }
            }
            FsNode::File { src } => {
                mount_dummy("mount", src, path.worker(), false)?;
            }
            FsNode::Symlink { target } => {
                module_log!("mklink", path.worker(), target);
                path.worker().create_symlink_to(target)?;
                if path.real().exists() {
                    clone_attr(path.real(), path.worker())?;
                }
            }
            FsNode::MagiskLink => {
                if let Some(name) = path.real().file_name()
                    && name == "supolicy"
                {
                    module_log!("mklink", path.worker(), "./magiskpolicy");
                    path.worker().create_symlink_to(cstr!("./magiskpolicy"))?;
                } else {
                    // Keep the standard ./magisk relative target so every
                    // app, shell (including Termux) and libsu can resolve `su`
                    // and go through magiskd's superuser authorization.
                    // Security comes from removing the fixed <magisk_tmp>/su
                    // link, the randomized internal entry, UID grant checks
                    // and revert_unmount() hiding runtime su mounts from
                    // DenyList apps.
                    module_log!("mklink", path.worker(), "./magisk");
                    path.worker().create_symlink_to(cstr!("./magisk"))?;
                }
            }
            FsNode::Whiteout => {
                module_log!("delete", path.real(), "null");
            }
        }
        Ok(())
    }
}


// ---------------------------------------------------------------------------
// OverlayFS module backend
//
// Magic Mount exposes every module file as a bind mount whose mountinfo root
// is "/adb/modules/<module>/...". Detection tools treat those root fields as
// a direct root-managed mount token, and per-process DenyList unmounting
// cannot hide them from isolated processes that inherit init's mount
// namespace.
//
// For pure module content directories (fonts, theme overlays, configs, ...)
// we mount a read-only, lowerdir-only OverlayFS view using the module
// directories directly as lower layers:
//
//   overlay on /system/fonts
//     lowerdir=<staging>/m/<module>/system/fonts:/system/fonts
//
// A lowerdir-only overlay does not need an upper/work layer, so it works on
// any kernel with basic overlayfs support and does not depend on tmpfs or
// ext4 upperdir validation. The mountinfo root of an OverlayFS mount is "/",
// so the exposed root token disappears while fonts/themes keep working
// everywhere. Because the result is a plain overlayfs mount it is also never
// removed by the DenyList unmount pass, so fonts and theme modules keep
// working inside denylisted apps. Runtime-only directories (su/magisk/zygisk
// injection, whiteouts, .replace) stay on Magic Mount and are stripped by the
// DenyList unmount pass. Any failure transparently falls back to Magic Mount.
// ---------------------------------------------------------------------------

const OVERLAY_SKIP_ROOTS: [&str; 5] = [
    "/system", "/product", "/vendor", "/system_ext", "/data",
];

// Legacy upperdir staging directory from earlier builds; clean it up on boot.
const LEGACY_OVERLAY_STAGING_BASE: &str = "/data/adb/.magisk_overlay";
static LEGACY_OVERLAY_CLEANED: AtomicBool = AtomicBool::new(false);

fn cleanup_legacy_overlay_staging() {
    if !LEGACY_OVERLAY_CLEANED.swap(true, Ordering::AcqRel) {
        let path = Utf8CString::from(LEGACY_OVERLAY_STAGING_BASE.to_string());
        if path.exists() {
            path.remove_all().ok();
        }
    }
}

fn overlay_normalize_path(path: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for comp in path.split('/') {
        match comp {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    format!("/{}", out.join("/"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OverlayBackend {
    // RAM-backed staging: zero flash writes, zero journal wear.
    Tmpfs,
    // Disk-backed staging: read-only lowerdir-only views only, no copy-up.
    Ext4,
}

impl OverlayBackend {
    fn as_str(self) -> &'static str {
        match self {
            OverlayBackend::Tmpfs => "tmpfs",
            OverlayBackend::Ext4 => "ext4",
        }
    }
}

// Negotiated in descending capability order. Each option is only usable when
// an upperdir/workdir exists, so disk-backed lowerdir-only views never pass
// them. Defaults are dropped gracefully on older kernels.
const OVERLAY_OPT_CANDIDATES: [&str; 5] = [
    "metacopy=on,index=on,xino=on,sparse=on",
    "metacopy=on,index=on,xino=on",
    "metacopy=on,index=on",
    "metacopy=on",
    "",
];

struct OverlayStaging {
    root: String,
    modules_link: String,
    inject_root: String,
    merge_root: String,
    upper_work: Option<(String, String)>,
    overlay_opts: String,
    backend: OverlayBackend,
}

impl OverlayStaging {
    fn detect_backend(root: &str) -> Option<OverlayBackend> {
        use nix::sys::statfs::{TMPFS_MAGIC, statfs};
        let s = statfs(root).ok()?;
        if s.filesystem_type() == TMPFS_MAGIC {
            Some(OverlayBackend::Tmpfs)
        } else {
            // ext4/ext2/ext3 and other block-backed filesystems are treated
            // conservatively as disk-backed to apply the same wear limits.
            Some(OverlayBackend::Ext4)
        }
    }

    // Probe either a full overlay (tmpfs upper/work + metacopy/index/xino/sparse
    // negotiated by the kernel) or a strictly read-only lowerdir-only overlay
    // (ext4 fallback, no copy-up writes). Returns the best supported options.
    fn probe(root: &str, full: bool) -> Option<String> {
        let lower = format!("{root}/p/l");
        let merged = format!("{root}/p/m");
        let lower_c = Utf8CString::from(lower.clone());
        let merged_c = Utf8CString::from(merged.clone());
        if lower_c.mkdirs(0o755).is_err() || merged_c.mkdirs(0o755).is_err() {
            warn!("overlay: unable to create probe directories under {root}");
            return None;
        }
        let upper = format!("{root}/p/u");
        let work = format!("{root}/p/w");
        if full
            && (Utf8CString::from(upper.clone()).mkdirs(0o755).is_err()
                || Utf8CString::from(work.clone()).mkdirs(0o755).is_err())
        {
            warn!("overlay: unable to create tmpfs upper/work probe under {root}");
            Utf8CString::from(format!("{root}/p")).remove_all().ok();
            return None;
        }
        let flags = MsFlags::MS_RDONLY
            | MsFlags::MS_NOSUID
            | MsFlags::MS_NODEV
            | MsFlags::MS_NOATIME
            | MsFlags::MS_NODIRATIME;
        let candidates: Vec<&str> = if full {
            OVERLAY_OPT_CANDIDATES.to_vec()
        } else {
            vec![""]
        };
        let mut selected = None;
        for opt in candidates {
            let data = if full {
                format!("lowerdir={lower},upperdir={upper},workdir={work}{}{opt}",
                    if opt.is_empty() { "" } else { "," })
            } else {
                format!("lowerdir={lower}")
            };
            let mut data = data;
            let data_c = Utf8CStr::from_string(&mut data);
            let mut merged_s = merged.clone();
            let merged_s_c = Utf8CStr::from_string(&mut merged_s);
            match nix::mount::mount(
                Some(cstr!("overlay")),
                merged_s_c,
                Some(cstr!("overlay")),
                flags,
                Some(data_c),
            ) {
                Ok(()) => {
                    let _ = merged_s_c.unmount();
                    selected = Some(opt.to_string());
                    break;
                }
                Err(e) => {
                    let _ = e;
                    debug!("overlay: probe with '{opt}' failed under {root}");
                }
            }
        }
        Utf8CString::from(format!("{root}/p")).remove_all().ok();
        if selected.is_none() {
            warn!("overlay: no supported overlay option set under {root}");
        }
        selected
    }

    fn prepare(root: &str, expected: OverlayBackend) -> Option<Self> {
        let backend = Self::detect_backend(root)?;
        if backend != expected {
            return None;
        }
        let root_c = Utf8CString::from(root.to_string());
        if root_c.mkdirs(0o755).is_err() {
            warn!("overlay: unable to create staging directory {root}");
            return None;
        }
        let link = format!("{root}/m");
        let link_c = Utf8CString::from(link.clone());
        let target = Utf8CString::from(MODULEROOT);
        if link_c.create_symlink_to(&target).is_err() {
            link_c.remove().ok();
            if link_c.create_symlink_to(&target).is_err() {
                warn!("overlay: unable to create neutral module link {link}");
                return None;
            }
        }
        // Full upper/work probe on tmpfs only; disk-backed staging is strictly
        // lowerdir-only to avoid copy-up writes and ext4 journal wear.
        let overlay_opts = Self::probe(root, backend == OverlayBackend::Tmpfs)?;
        let upper_work = if backend == OverlayBackend::Tmpfs {
            let upper = format!("{root}/u");
            let work = format!("{root}/w");
            if Utf8CString::from(upper.clone()).mkdirs(0o755).is_err()
                || Utf8CString::from(work.clone()).mkdirs(0o755).is_err()
            {
                return None;
            }
            Some((upper, work))
        } else {
            None
        };
        let merge_root = format!("{root}/compact");
        if backend == OverlayBackend::Tmpfs
            && Utf8CString::from(merge_root.clone()).mkdirs(0o755).is_err()
        {
            return None;
        }
        // Runtime injections (su/magisk/zygisk libs) are materialized on tmpfs
        // whenever possible so ext4 never sees per-boot metadata churn.
        let tmp_inject = format!(
            "{}/{}",
            get_magisk_tmp().as_str(),
            intl_path("overlay_inject")
        );
        let inject_root = if backend == OverlayBackend::Tmpfs
            || Utf8CString::from(tmp_inject.clone()).mkdirs(0o755).is_ok()
        {
            tmp_inject
        } else {
            format!("{root}/inject")
        };
        if !overlay_opts.is_empty() {
            info!("overlay: negotiated kernel options: {overlay_opts}");
        }
        Some(OverlayStaging {
            root: root.to_string(),
            modules_link: link,
            inject_root,
            merge_root,
            upper_work,
            overlay_opts,
            backend,
        })
    }

    fn create() -> Option<Self> {
        let tmp = get_magisk_tmp();
        let tmp_root = format!("{}/{}", tmp.as_str(), intl_path("overlay"));
        // 1. Preferred: tmpfs (RAM) with full writable overlay support.
        if let Some(staging) = Self::prepare(&tmp_root, OverlayBackend::Tmpfs) {
            Self::record_backend(staging.backend);
            info!(
                "overlay: using tmpfs backend at {} (no flash writes)",
                staging.root
            );
            return Some(staging);
        }
        // 2. tmpfs mount with a bounded size if the inherited magisk tmpfs is
        //    too small or the kernel rejected its overlay upper layer.
        let bounded = format!("{}/{}", tmp.as_str(), intl_path("overlay_tmpfs"));
        let bounded_c = Utf8CString::from(bounded.clone());
        let mut bounded_s = bounded.clone();
        let bounded_s_c = Utf8CStr::from_string(&mut bounded_s);
        if bounded_c.mkdirs(0o755).is_ok()
            && nix::mount::mount(
                Some(cstr!("tmpfs")),
                bounded_s_c,
                Some(cstr!("tmpfs")),
                MsFlags::MS_NODEV | MsFlags::MS_NOSUID | MsFlags::MS_NOATIME | MsFlags::MS_NODIRATIME,
                Some(cstr!("size=48m,mode=700")),
            )
            .is_ok()
        {
            if let Some(staging) = Self::prepare(&bounded, OverlayBackend::Tmpfs) {
                Self::record_backend(staging.backend);
                info!(
                    "overlay: using bounded tmpfs backend at {} (no flash writes)",
                    staging.root
                );
                return Some(staging);
            }
            bounded_c.unmount().ok();
        }
        // 3. Fallback: disk-backed (ext4/f2fs). Reuse a fixed staging name so
        //    repeated boots do not churn directory metadata / ext4 journal.
        let fixed = "magisk_ov";
        let candidates = [
            format!("/mnt/vendor/{fixed}"),
            format!("/mnt/{fixed}"),
            format!("/data/local/tmp/{fixed}"),
        ];
        for root in candidates {
            if let Some(staging) = Self::prepare(&root, OverlayBackend::Ext4) {
                Self::record_backend(staging.backend);
                info!(
                    "overlay: using ext4-compatible read-only backend at {} (noatime/nodiratime, no upperdir)",
                    staging.root
                );
                return Some(staging);
            }
        }
        warn!("overlay: no usable staging directory; falling back to Magic Mount");
        None
    }

    fn record_backend(backend: OverlayBackend) {
        let path = format!(
            "{}/{}",
            get_magisk_tmp().as_str(),
            intl_path("overlay_backend")
        );
        // TRIM is owned by the underlying block filesystem: inherit online
        // discard only when /data already enables it, otherwise rely on the
        // platform's periodic fstrim. Never trigger a full-disk fstrim from the
        // overlay path, which would add avoidable flash wear.
        let discard = parse_mount_info("self")
            .into_iter()
            .find(|m| m.target == "/data")
            .is_some_and(|m| m.fs_option.split(',').any(|o| o == "discard"));
        let trim = if discard { "discard" } else { "periodic-fstrim" };
        let _ = std::fs::write(path, format!("{}\n{trim}", backend.as_str()));
    }

    fn layer_path(&self, layer: &str) -> String {
        let norm = overlay_normalize_path(layer);
        match norm.strip_prefix(MODULEROOT) {
            Some(rest) => format!("{}{rest}", self.modules_link),
            None => norm,
        }
    }
}

fn overlay_node_has_replace(node: &FsNode) -> bool {
    let FsNode::Directory { children, .. } = node else {
        return false;
    };
    for (name, child) in children {
        if name == ".replace" || overlay_node_has_replace(child) {
            return true;
        }
    }
    false
}

// Whether the subtree contains Magisk runtime injections that can be
// materialized into a neutral lowerdir layer. Whiteouts and .replace are not
// supported by a lowerdir-only overlay and force a Magic Mount fallback.
fn overlay_node_inject_support(node: &FsNode, module_mnt_prefix: &str) -> Result<bool, ()> {
    let FsNode::Directory { children, .. } = node else {
        return Ok(false);
    };
    let mut has_inject = false;
    for (name, child) in children {
        if name == ".replace" {
            return Err(());
        }
        match child {
            FsNode::Directory { .. } => {
                if overlay_node_inject_support(child, module_mnt_prefix)? {
                    has_inject = true;
                }
            }
            FsNode::File { src } => {
                if !src.as_str().starts_with(module_mnt_prefix) {
                    has_inject = true;
                }
            }
            FsNode::MagiskLink | FsNode::Symlink { .. } => has_inject = true,
            FsNode::Whiteout => return Err(()),
        }
    }
    Ok(has_inject)
}

// Materialize the Magisk runtime injections into a persistent neutral layer
// that can be used as the highest-priority lowerdir of an overlay mount.
// This lets /system/bin, /system/lib64, etc. use OverlayFS instead of a tmpfs
// Magic Mount worker, while keeping standard ./magisk su symlinks intact.
fn materialize_inject_nodes(
    node: &FsNode,
    inject_dir: &str,
    module_mnt_prefix: &str,
) -> bool {
    let FsNode::Directory { children, .. } = node else {
        return true;
    };
    if Utf8CString::from(inject_dir.to_string()).mkdirs(0o755).is_err() {
        return false;
    }
    for (name, child) in children {
        let dest = format!("{inject_dir}/{name}");
        let dest_c = Utf8CString::from(dest.clone());
        match child {
            FsNode::Directory { .. } => {
                if !materialize_inject_nodes(child, &dest, module_mnt_prefix) {
                    return false;
                }
            }
            FsNode::File { src } => {
                if src.as_str().starts_with(module_mnt_prefix) {
                    continue;
                }
                if std::fs::copy(src.as_str(), &dest).is_err() {
                    return false;
                }
                let _ = std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o755));
            }
            FsNode::MagiskLink => {
                let ok = if name == "supolicy" {
                    dest_c.create_symlink_to(cstr!("./magiskpolicy"))
                } else {
                    dest_c.create_symlink_to(cstr!("./magisk"))
                };
                if ok.is_err() {
                    return false;
                }
            }
            FsNode::Symlink { target } => {
                if dest_c.create_symlink_to(target).is_err() {
                    return false;
                }
            }
            FsNode::Whiteout => return false,
        }
    }
    true
}

fn dir_has_content(path: &str) -> bool {
    std::fs::read_dir(path)
        .ok()
        .and_then(|mut it| it.next())
        .is_some()
}

// Merge one layer's tree into a compacted tmpfs layer. Higher-priority layers
// are merged first, so later paths that already exist are skipped. Files are
// symlinked to the neutral staging tree (never to /adb/modules), keeping the
// mountinfo layer path neutral while preserving file contents and modes.
fn merge_layer_tree(src: &str, dest: &str) -> bool {
    let Ok(entries) = std::fs::read_dir(src) else {
        return false;
    };
    if Utf8CString::from(dest.to_string()).mkdirs(0o755).is_err() {
        return false;
    }
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            return false;
        };
        let s = format!("{src}/{name}");
        let d = format!("{dest}/{name}");
        if std::fs::symlink_metadata(&d).is_ok() {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(&s) else {
            continue;
        };
        if meta.file_type().is_dir() {
            if !merge_layer_tree(&s, &d) {
                return false;
            }
        } else {
            let src_c = Utf8CString::from(s);
            let dest_c = Utf8CString::from(d);
            if dest_c.create_symlink_to(&src_c).is_err() {
                return false;
            }
        }
    }
    true
}

// Reduce OverlayFS lowerdir depth: normalize paths, drop duplicates, empty
// layers and the real directory itself, then collapse adjacent module layers
// into one tmpfs layer when there are too many. Fewer layers means fewer
// per-lookup dentry traversals on every file access.
fn compact_lower_layers(
    lower_dirs: &mut Vec<String>,
    real: &str,
    merge_root: Option<&str>,
) -> usize {
    let before = lower_dirs.len();
    let mut seen = BTreeSet::new();
    lower_dirs.retain(|p| {
        let norm = overlay_normalize_path(p);
        norm != real && dir_has_content(&norm) && seen.insert(norm)
    });
    for p in lower_dirs.iter_mut() {
        *p = overlay_normalize_path(p);
    }
    let Some(merge_root) = merge_root else {
        return before - lower_dirs.len();
    };
    if lower_dirs.len() <= 3 {
        return before - lower_dirs.len();
    }
    // Keep the runtime injection layer separate: its relative symlinks
    // (./magisk, ./magiskpolicy) must resolve inside that same directory.
    let inject_count = usize::from(
        lower_dirs
            .first()
            .is_some_and(|p| p.contains("overlay_inject") || p.ends_with("/inject")),
    );
    if lower_dirs.len() - inject_count < 3 {
        return before - lower_dirs.len();
    }
    let tag = real.trim_start_matches('/').replace('/', "_");
    let merged = format!("{merge_root}/{tag}");
    Utf8CString::from(merged.clone()).remove_all().ok();
    let mut ok = true;
    for src in &lower_dirs[inject_count..] {
        if !merge_layer_tree(src, &merged) {
            ok = false;
            break;
        }
    }
    if ok {
        lower_dirs.truncate(inject_count);
        lower_dirs.insert(inject_count, merged);
        info!("overlay: compacted lower layers for {real}");
    }
    before - lower_dirs.len()
}

fn overlay_mount_flags(real: &str) -> MsFlags {
    // Always disable access-time updates: on ext4/f2fs lower layers this avoids
    // a metadata write (and journal commit) on every read of an overlaid file.
    let mut flags = MsFlags::MS_RDONLY
        | MsFlags::MS_NOSUID
        | MsFlags::MS_NODEV
        | MsFlags::MS_NOATIME
        | MsFlags::MS_NODIRATIME;
    for info in parse_mount_info("self") {
        if info.target == real {
            for opt in info.fs_option.split(',') {
                match opt {
                    "noatime" => flags |= MsFlags::MS_NOATIME,
                    "nodiratime" => flags |= MsFlags::MS_NODIRATIME,
                    "noexec" => flags |= MsFlags::MS_NOEXEC,
                    _ => {}
                }
            }
            break;
        }
    }
    flags
}

struct OverlayMounter<'a> {
    staging: OverlayStaging,
    existing_targets: &'a [String],
    module_mnt_prefix: String,
    inject_root: String,
    mounted: Vec<String>,
}

impl OverlayMounter<'_> {
    fn can_mount(&self, real: &str, node: &FsNode) -> bool {
        let FsNode::Directory { layers, .. } = node else {
            return false;
        };
        if OVERLAY_SKIP_ROOTS.contains(&real) {
            return false;
        }
        let Ok(has_inject) = overlay_node_inject_support(node, &self.module_mnt_prefix) else {
            return false;
        };
        if layers.is_empty() && !has_inject {
            return false;
        }
        match std::fs::symlink_metadata(real) {
            Ok(meta) if meta.file_type().is_dir() => {}
            _ => return false,
        }
        let prefix = format!("{real}/");
        if self
            .existing_targets
            .iter()
            .any(|target| target.starts_with(&prefix))
        {
            return false;
        }
        if overlay_node_has_replace(node) {
            return false;
        }
        // Exclude module partition symlinks/duplicate subtrees at the system root;
        // those directories are mounted individually at their real paths instead.
        if real == "/system" {
            for layer in layers {
                let base = self.staging.layer_path(layer.as_str());
                for name in ["product", "vendor", "system_ext"] {
                    if std::fs::symlink_metadata(format!("{base}/{name}")).is_ok() {
                        return false;
                    }
                }
            }
        }
        true
    }

    fn mount_overlay(&mut self, real: &str, node: &FsNode) -> bool {
        let FsNode::Directory { layers, .. } = node else {
            return false;
        };
        let mut lower_dirs = Vec::new();
        for layer in layers {
            let mapped = self.staging.layer_path(layer.as_str());
            if Utf8CString::from(mapped.clone())
                .get_attr()
                .map(|a| a.is_dir())
                .unwrap_or(false)
            {
                lower_dirs.push(mapped);
            }
        }
        // Materialize Magisk runtime injections (su, magisk, resetprop,
        // zygisk libs) into a neutral persistent layer so directories that
        // contain them no longer need a Magic Mount tmpfs worker.
        if matches!(
            overlay_node_inject_support(node, &self.module_mnt_prefix),
            Ok(true)
        ) {
            let inject_dir = format!("{}{}", self.inject_root, real.trim_start_matches('/'));
            if materialize_inject_nodes(node, &inject_dir, &self.module_mnt_prefix) {
                lower_dirs.insert(0, inject_dir);
            } else {
                warn!("overlay: failed to stage runtime injections for {real}");
                return false;
            }
        }
        if lower_dirs.is_empty() {
            warn!("overlay: no accessible lower layers for {real}");
            return false;
        }
        let merge_root = (self.staging.backend == OverlayBackend::Tmpfs)
            .then_some(self.staging.merge_root.as_str());
        let removed = compact_lower_layers(&mut lower_dirs, real, merge_root);
        if removed > 0 {
            debug!("overlay: eliminated {removed} redundant layer(s) for {real}");
        }
        // Real directory is the lowest-priority layer so untouched stock files
        // remain visible in the merged view.
        lower_dirs.push(real.to_string());
        let lower = format!("lowerdir={}", lower_dirs.join(":"));
        let mut attempts = Vec::new();
        if let Some((upper, work)) = &self.staging.upper_work {
            let base = format!("{lower},upperdir={upper},workdir={work}");
            if !self.staging.overlay_opts.is_empty() {
                attempts.push(format!("{base},{}", self.staging.overlay_opts));
            }
            attempts.push(base);
        }
        attempts.push(lower);
        let mut real_s = real.to_string();
        let real_c = Utf8CStr::from_string(&mut real_s);
        let flags = overlay_mount_flags(real);
        let mut last_err = None;
        for mut data in attempts {
            let data_c = Utf8CStr::from_string(&mut data);
            match nix::mount::mount(
                Some(cstr!("overlay")),
                real_c,
                Some(cstr!("overlay")),
                flags,
                Some(data_c),
            ) {
                Ok(()) => {
                    info!("overlay: mounted module content on {real} ({} layer(s))", lower_dirs.len());
                    self.mounted.push(real.to_string());
                    return true;
                }
                Err(e) => last_err = Some(e),
            }
        }
        warn!("overlay: mount failed on {real} ({last_err:?})");
        false
    }

    fn walk(&mut self, real: &str, node: &mut FsNode) {
        if self.can_mount(real, node) && self.mount_overlay(real, node) {
            *node = FsNode::new_dir();
            return;
        }
        let FsNode::Directory { children, .. } = node else {
            return;
        };
        for (name, child) in children.iter_mut() {
            if matches!(child, FsNode::Directory { .. }) {
                let child_real = format!("{real}/{name}");
                self.walk(&child_real, child);
            }
        }
    }
}

fn apply_overlay_mounts(roots: &mut BTreeMap<&str, FsNode>) {
    cleanup_legacy_overlay_staging();
    let Some(staging) = OverlayStaging::create() else {
        return;
    };
    let existing_targets: Vec<String> = parse_mount_info("self")
        .into_iter()
        .map(|MountInfo { target, .. }| target)
        .collect();
    let module_mnt_prefix = format!(
        "{}/{}",
        get_magisk_tmp().as_str(),
        intl_path("modules")
    );
    // Injections are staged on tmpfs whenever possible so ext4 backends stay
    // read-only; clear any stale contents from a previous boot.
    let inject_root = staging.inject_root.clone();
    Utf8CString::from(inject_root.clone()).remove_all().ok();
    let mut mounter = OverlayMounter {
        staging,
        existing_targets: &existing_targets,
        module_mnt_prefix,
        inject_root,
        mounted: Vec::new(),
    };
    for (dir, root) in roots.iter_mut() {
        let real = format!("/{dir}");
        mounter.walk(&real, root);
    }
    if mounter.mounted.is_empty() {
        warn!("overlay: no directory views overlaid; Magic Mount handles everything");
    } else {
        info!(
            "overlay: {} directory view(s) overlaid, Magic Mount handles the rest",
            mounter.mounted.len()
        );
    }
    // Disk-backed staging is no longer needed once the kernel has resolved
    // lowerdir paths. The tmpfs backend keeps its upper/work/compact dirs in
    // RAM (tiny, no flash wear) so active overlay references stay intact.
    let stage_root = mounter.staging.root.clone();
    if mounter.staging.backend == OverlayBackend::Ext4
        || stage_root.ends_with(intl_path("overlay_tmpfs").as_str())
    {
        if stage_root.ends_with(intl_path("overlay_tmpfs").as_str()) {
            Utf8CString::from(stage_root.clone()).unmount().ok();
        }
        Utf8CString::from(stage_root).remove_all().ok();
    }
}


// ---------------------------------------------------------------------------
// Sanitizing mounts created by module scripts
//
// Some modules bind mount files directly from /data/adb/modules (for example
// Zygisk-LSPosed's dex2oat wrappers) or create tmpfs binds under /data/adb.
// Those mounts bypass the OverlayFS backend above yet still expose a
// root-managed path token in /proc/self/mountinfo. Convert writable file
// binds under /data into regular files and replace read-only file binds with
// a lowerdir-only OverlayFS view of their parent directory.
// ---------------------------------------------------------------------------

fn is_exposed_module_mount(info: &MountInfo) -> bool {
    if info.root == "/" {
        return false;
    }
    if info.root.contains("/adb/modules")
        || info.root.contains("/data/adb")
        || info.source.contains("/adb/modules")
        || info.source.contains("/data/adb")
    {
        return true;
    }
    info.target.starts_with("/data/adb/")
}

fn resolve_exposed_source(info: &MountInfo, mounts: &[MountInfo]) -> Option<String> {
    let mut fallback: Option<(usize, String)> = None;
    for m in mounts {
        if m.id == info.id || m.target == info.target || m.device != info.device {
            continue;
        }
        let rel = if m.root == "/" {
            info.root.trim_start_matches('/')
        } else {
            let prefix = m.root.trim_end_matches('/');
            if !(info.root == m.root || info.root.starts_with(&format!("{prefix}/"))) {
                continue;
            }
            info.root
                .strip_prefix(prefix)
                .unwrap_or("")
                .trim_start_matches('/')
        };
        let mut path = m.target.trim_end_matches('/').to_string();
        if path.is_empty() {
            path.push('/');
        }
        if !rel.is_empty() {
            if !path.ends_with('/') {
                path.push('/');
            }
            path.push_str(rel);
        }
        if m.root == "/" {
            return Some(path);
        }
        if fallback
            .as_ref()
            .map(|(len, _)| m.root.len() > *len)
            .unwrap_or(true)
        {
            fallback = Some((m.root.len(), path));
        }
    }
    fallback.map(|(_, p)| p)
}

fn materialize_bind_file(target: &str, source: &str) -> bool {
    let source_c = Utf8CString::from(source.to_string());
    let target_c = Utf8CString::from(target.to_string());
    match source_c.get_attr() {
        Ok(attr) if attr.is_file() => {}
        _ => {
            warn!("mount: exposed source is not a readable file: {source}");
            return false;
        }
    }
    let Some(parent) = Path::new(target).parent().and_then(|p| p.to_str()) else {
        return false;
    };
    let Some(name) = Path::new(target).file_name().and_then(|p| p.to_str()) else {
        return false;
    };
    let tmp_c = Utf8CString::from(format!("{parent}/.magisk_unbind_{name}"));
    if source_c.copy_to(&tmp_c).is_err() {
        warn!("mount: failed to copy exposed file {source}");
        tmp_c.remove().ok();
        return false;
    }
    if let Err(e) = target_c.unmount() {
        warn!("mount: failed to detach exposed mount {target}: {e:?}");
        tmp_c.remove().ok();
        return false;
    }
    if tmp_c.move_to(&target_c).is_err() {
        warn!("mount: failed to materialize exposed mount {target}");
        tmp_c.remove().ok();
        let _ = source_c.bind_mount_to(&target_c, false);
        return false;
    }
    info!("mount: materialized exposed mount into regular file {target}");
    true
}

fn mount_sanitized_overlay(target: &str, layer_dirs: &[String]) -> bool {
    if layer_dirs.is_empty() {
        return false;
    }
    let mut lower_dirs = layer_dirs.to_vec();
    lower_dirs.push(target.to_string());
    let mut data = format!("lowerdir={}", lower_dirs.join(":"));
    let data_c = Utf8CStr::from_string(&mut data);
    let mut target_s = target.to_string();
    let target_c = Utf8CStr::from_string(&mut target_s);
    let flags = overlay_mount_flags(target);
    match nix::mount::mount(
        Some(cstr!("overlay")),
        target_c,
        Some(cstr!("overlay")),
        flags,
        Some(data_c),
    ) {
        Ok(()) => true,
        Err(e) => {
            warn!("mount: sanitize overlay failed on {target}: {e:?}");
            false
        }
    }
}

// Built-in secure su (default and the only mode; there is no toggle):
//  - Remove the fixed `<magisk_tmp>/su` symlink so classic detection paths
//    (/sbin/su, /debug_ramdisk/su) never resolve.
//  - Keep a single su entry inside the per-boot randomized internal directory
//    (`<magisk_tmp>/<intlroot>/su -> ../magisk`) for internal/ADB callers.
//  - PATH su entries injected by inject_magisk_bins() use a relative `./magisk`
//    target, NOT this link, so libsu, Termux, shells and the standard superuser
//    authorization prompt work for every app. Root access is enforced solely by
//    magiskd's per-UID superuser grant table; DenyList apps lose the runtime
//    mount via revert_unmount() and cannot see su at all.
pub fn setup_secure_su() {
    let tmp = get_magisk_tmp();
    if tmp.is_empty() {
        return;
    }

    let mut su_buf = cstr::buf::default();
    let su_link = su_buf.append_path(tmp).append_path("su");
    let mut intl_buf = cstr::buf::default();
    let intl_su = intl_buf.append_path(tmp).append_path(intl_path("su"));
    let _ = || -> LoggedResult<()> {
        // Always remove the fixed compatibility link, including any stale
        // link left by an earlier build.
        su_link.remove().ok();
        let intl_dir = Utf8CString::from(format!("{}/{}", tmp.as_str(), intlroot()));
        intl_dir.mkdirs(0o711).ok();
        if !intl_su.exists() {
            intl_su.create_symlink_to(cstr!("../magisk"))?;
        }
        Ok(())
    }();
    info!("su: secure su active (fixed path removed, randomized internal entry, grant-enforced)");
}

// Never detach a base system partition in init's namespace, but allow user
// hidden paths anywhere else (including overlays whose root is "/") and allow
// root-token exposing overlays to be removed from init's namespace.
fn is_safe_to_unexpose(info: &base::MountInfo, hide_paths: &[&str]) -> bool {
    const PROTECTED: [&str; 8] = [
        "/", "/system", "/vendor", "/product", "/system_ext", "/data", "/apex", "/mnt",
    ];
    if PROTECTED.contains(&info.target.as_str()) {
        return false;
    }
    if crate::mount::is_root_runtime_mount(info) {
        return false;
    }
    let hidden = crate::mount::matches_hidden_path(info, hide_paths);
    if hidden {
        return true;
    }
    if info.root.starts_with("/adb/modules") && info.target.starts_with("/apex/")
        || crate::mount::is_root_token_mount(info)
    {
        // OverlayFS records have root="/"; only unexpose them if their layer
        // options literally carry a root-managed token.
        return info.root != "/" || info.fs_option.contains("/adb/modules")
            || info.fs_option.contains("/data/adb");
    }
    false
}

fn unmount_exposed_mounts(hide_paths: &[&str]) -> usize {
    let mounts = parse_mount_info("self");
    let mut targets: Vec<String> = mounts
        .iter()
        .filter(|m| is_safe_to_unexpose(m, hide_paths))
        .map(|m| m.target.clone())
        .collect();
    // Deepest targets first so child binds are detached before their parents.
    targets.sort_by_key(|t| std::cmp::Reverse(t.len()));
    let mut count = 0;
    for target in targets {
        let target = Utf8CString::from(target);
        if target.unmount().is_ok() {
            info!("mount: unexposed root mount at {}", target);
            count += 1;
        } else {
            warn!("mount: failed to unexpose root mount at {}", target);
        }
    }
    count
}

/// Remove root-managed / module-exposing mounts after module scripts have
/// finished. Android 17+ zygote_next isolated native services inherit init's
/// mount namespace (not the app namespace), so the Zygisk unshare hook never
/// runs for them and mounts merely hidden in our namespace remain visible to
/// Duck Detector. We clean our own namespace and fork a short-lived helper
/// that enters /proc/1/ns/mnt to remove the same root=/adb/modules/... binds
/// (and any user hidden path) directly from init's namespace.
///
/// Returns (daemon_namespace_removed, init_namespace_removed).
pub fn unexpose_hidden_mounts() -> (usize, usize) {
    let hide_str = get_hide_paths_rs();
    let hide_paths: Vec<&str> = hide_str
        .lines()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    let count = unmount_exposed_mounts(&hide_paths);

    let mut init_count = 0;
    match unsafe { libc::fork() } {
        0 => {
            if let Ok(file) = std::fs::File::open("/proc/1/ns/mnt")
                && unsafe { libc::setns(file.as_raw_fd(), libc::CLONE_NEWNS) } == 0
            {
                let n = unmount_exposed_mounts(&hide_paths);
                unsafe { libc::_exit(n.min(250) as i32) };
            } else {
                warn!("mount: unable to enter init mount namespace");
            }
            unsafe { libc::_exit(255) };
        }
        -1 => warn!("mount: failed to fork init namespace cleanup helper"),
        pid => {
            let mut status = 0;
            unsafe { libc::waitpid(pid, &mut status, 0) };
            if libc::WIFEXITED(status) {
                let code = libc::WEXITSTATUS(status);
                if code == 255 {
                    warn!("mount: init namespace cleanup failed");
                } else {
                    init_count = code as usize;
                }
            }
        }
    }
    (count, init_count)
}

/// Backend chosen at boot: "<backend>\n<trim>" or "uninitialized".
pub fn overlay_backend_status() -> String {
    let path = format!(
        "{}/{}",
        get_magisk_tmp().as_str(),
        intl_path("overlay_backend")
    );
    std::fs::read_to_string(path)
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "uninitialized".to_string())
}

/// List root-exposing mounts still visible in the daemon namespace (diagnostics).
pub fn list_exposed_mounts() -> Vec<String> {
    let hide_str = get_hide_paths_rs();
    let hide_paths: Vec<&str> = hide_str
        .lines()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    parse_mount_info("self")
        .into_iter()
        .filter(|m| is_exposed_mount(m, &hide_paths))
        .map(|m| format!("{} [{}; root={}; source={}; opts={}]", m.target, m.fs_type, m.root, m.source, m.fs_option))
        .collect()
}

pub fn sanitize_exposed_mounts() {
    let mounts = parse_mount_info("self");
    let exposed: Vec<&MountInfo> = mounts
        .iter()
        .filter(|m| is_exposed_module_mount(m))
        .collect();
    if exposed.is_empty() {
        return;
    }

    let mut staging: Option<OverlayStaging> = None;
    let mut overlay_parents: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    let mut overlay_dirs: Vec<(String, String)> = Vec::new();

    for mount in exposed {
        let Some(source) = resolve_exposed_source(mount, &mounts) else {
            warn!(
                "mount: unable to resolve source for exposed mount {} (root={})",
                mount.target, mount.root
            );
            continue;
        };
        let target_c = Utf8CString::from(mount.target.clone());
        let Ok(attr) = target_c.get_attr() else {
            warn!("mount: unable to stat exposed mount {}", mount.target);
            continue;
        };
        if attr.is_file() {
            if mount.target.starts_with("/data/")
                && !mount.target.starts_with(MODULEROOT)
            {
                materialize_bind_file(&mount.target, &source);
            } else if let Some(parent) = Path::new(&mount.target).parent().and_then(|p| p.to_str())
            {
                overlay_parents
                    .entry(parent.to_string())
                    .or_default()
                    .push((mount.target.clone(), source));
            }
        } else if attr.is_dir() {
            overlay_dirs.push((mount.target.clone(), source));
        }
    }

    let ensure_staging = |slot: &mut Option<OverlayStaging>| -> Option<String> {
        if slot.is_none() {
            *slot = OverlayStaging::create();
        }
        slot.as_ref().map(|s| s.root.clone())
    };

    let mut layer_idx = 0usize;

    for (parent, files) in overlay_parents {
        let Some(root) = ensure_staging(&mut staging) else {
            warn!("mount: no staging available for exposed mounts under {parent}");
            continue;
        };
        layer_idx += 1;
        let layer = format!("{root}/layer{layer_idx}");
        if Utf8CString::from(layer.clone()).mkdirs(0o755).is_err() {
            warn!("mount: unable to create sanitize layer for {parent}");
            continue;
        }
        let mut copied = Vec::new();
        let mut copied_ok = true;
        for (target, source) in &files {
            let Some(name) = Path::new(target).file_name().and_then(|p| p.to_str()) else {
                copied_ok = false;
                break;
            };
            let dest = Utf8CString::from(format!("{layer}/{name}"));
            let source_c = Utf8CString::from(source.clone());
            if source_c.copy_to(&dest).is_err() {
                warn!("mount: failed to stage exposed file {source}");
                copied_ok = false;
                break;
            }
            copied.push((target.clone(), source.clone()));
        }
        if !copied_ok {
            continue;
        }
        let mut unmounted = Vec::new();
        let mut ok = true;
        for (target, _) in &copied {
            if let Err(e) = Utf8CString::from(target.clone()).unmount() {
                warn!("mount: failed to detach exposed mount {target}: {e:?}");
                ok = false;
                break;
            }
            unmounted.push(target.clone());
        }
        if !ok {
            for (target, source) in &copied {
                if unmounted.contains(target) {
                    let _ = Utf8CString::from(source.clone())
                        .bind_mount_to(&Utf8CString::from(target.clone()), false);
                }
            }
            continue;
        }
        if mount_sanitized_overlay(&parent, std::slice::from_ref(&layer)) {
            info!(
                "mount: replaced {} exposed file bind mount(s) under {} with OverlayFS",
                copied.len(),
                parent
            );
        } else {
            for (target, source) in &copied {
                let _ = Utf8CString::from(source.clone())
                    .bind_mount_to(&Utf8CString::from(target.clone()), false);
            }
        }
    }

    for (target, source) in overlay_dirs {
        let Some(root) = ensure_staging(&mut staging) else {
            warn!("mount: no staging available for exposed directory {target}");
            continue;
        };
        layer_idx += 1;
        let alias = Utf8CString::from(format!("{root}/dir{layer_idx}"));
        let source_c = Utf8CString::from(source.clone());
        if alias.create_symlink_to(&source_c).is_err() {
            alias.remove().ok();
            if alias.create_symlink_to(&source_c).is_err() {
                warn!("mount: unable to link exposed directory source for {target}");
                continue;
            }
        }
        let target_c = Utf8CString::from(target.clone());
        if let Err(e) = target_c.unmount() {
            warn!("mount: failed to detach exposed directory mount {target}: {e:?}");
            continue;
        }
        let alias_path = format!("{root}/dir{layer_idx}");
        if mount_sanitized_overlay(&target, &[alias_path]) {
            info!("mount: replaced exposed directory mount {target} with OverlayFS");
        } else {
            let _ = source_c.bind_mount_to(&target_c, false);
        }
    }
}

fn get_path_env() -> String {
    std::env::var_os("PATH")
        .and_then(|s| s.into_string().ok())
        .unwrap_or_default()
}

fn inject_magisk_bins(system: &mut FsNode, is_emulator: bool) {
    fn inject(children: &mut FsNodeMap) {
        let mut path = cstr::buf::default().join_path(get_magisk_tmp());

        // Inject binaries

        let len = path.len();
        path.append_path("magisk");
        children.insert(
            "magisk".to_string(),
            FsNode::File {
                src: path.to_owned(),
            },
        );

        path.truncate(len);
        path.append_path("magiskpolicy");
        children.insert(
            "magiskpolicy".to_string(),
            FsNode::File {
                src: path.to_owned(),
            },
        );

        // Inject applet symlinks with a relative ./magisk target: PATH su is
        // independent of the fixed <magisk_tmp>/su path (removed by
        // setup_secure_su) so the superuser authorization flow works for all
        // apps; DenyList apps lose this runtime mount via revert_unmount().
        children.insert("su".to_string(), FsNode::MagiskLink);
        children.insert("resetprop".to_string(), FsNode::MagiskLink);
        children.insert("supolicy".to_string(), FsNode::MagiskLink);
    }

    // Strip /system prefix to insert correct node
    fn strip_system_prefix(orig_item: &str) -> String {
        match orig_item.strip_prefix("/system/") {
            Some(rest) => format!("/{rest}"),
            None => orig_item.to_string(),
        }
    }

    let path_env = get_path_env();
    let mut candidates = vec![];

    for orig_item in path_env.split(':') {
        // Filter non-suitable paths
        if !MAGISK_BIN_INJECT_PARTITIONS
            .iter()
            .any(|p| orig_item.starts_with(p.as_str()))
        {
            continue;
        }
        // Flatten apex path is not suitable too
        if orig_item.starts_with("/system/apex/") {
            continue;
        }

        // We want to keep /system/xbin/su on emulators (for debugging)
        if is_emulator && orig_item.starts_with("/system/xbin") {
            continue;
        }

        // Override existing su first
        let su_path = Utf8CString::from(format!("{orig_item}/su"));
        if su_path.exists() {
            let item = strip_system_prefix(orig_item);
            candidates.push((item, 0));
            break;
        }

        let path = Utf8CString::from(orig_item);
        if let Ok(attr) = path.get_attr()
            && (attr.st.st_mode & 0x0001) != 0
            && let Ok(mut dir) = Directory::open(&path)
        {
            let mut count = 0;
            if dir
                .pre_order_walk(|e| {
                    if e.is_file() {
                        count += 1;
                    }
                    Ok(WalkResult::Continue)
                })
                .is_err()
            {
                // Skip, we cannot ensure the result is correct
                continue;
            }
            let item = strip_system_prefix(orig_item);
            candidates.push((item, count));
        }
    }

    // Sort by amount of files
    candidates.sort_by_key(|&(_, count)| count);

    'path_loop: for candidate in candidates {
        let components = Path::new(&candidate.0)
            .components()
            .filter(|c| matches!(c, Component::Normal(_)))
            .filter_map(|c| c.as_os_str().to_str());

        let mut curr = match system {
            FsNode::Directory { children, .. } => children,
            _ => continue,
        };

        for dir in components {
            let node = curr.entry(dir.to_owned()).or_insert_with(FsNode::new_dir);
            match node {
                FsNode::Directory { children, .. } => curr = children,
                _ => continue 'path_loop,
            }
        }

        // Found a suitable path, done
        inject(curr);
        return;
    }

    // If still not found, directly inject into /system/bin
    let node = system
        .children()
        .map(|c| c.entry("bin".to_string()).or_insert_with(FsNode::new_dir));
    if let Some(FsNode::Directory { children, .. }) = node {
        inject(children)
    }
}

fn inject_zygisk_bins(name: &str, system: &mut FsNode) {
    #[cfg(target_pointer_width = "64")]
    let has_32_bit = cstr!("/system/bin/linker").exists();

    #[cfg(target_pointer_width = "32")]
    let has_32_bit = true;

    if has_32_bit {
        let lib = system
            .children()
            .map(|c| c.entry("lib".to_string()).or_insert_with(FsNode::new_dir));
        if let Some(FsNode::Directory { children, .. }) = lib {
            let mut bin_path = cstr::buf::default().join_path(get_magisk_tmp());

            #[cfg(target_pointer_width = "64")]
            bin_path.append_path("magisk32");

            #[cfg(target_pointer_width = "32")]
            bin_path.append_path("magisk");

            // There are some devices that announce ABI as 64 bit only, but ship with linker
            // because they make use of a special 32 bit to 64 bit translator (such as tango).
            // In this case, magisk32 does not exist, so inserting it will cause bind mount
            // failure and affect module mount. Native bridge injection does not support these
            // kind of translators anyway, so simply check if magisk32 exists here.
            if bin_path.exists() {
                children.insert(
                    name.to_string(),
                    FsNode::File {
                        src: bin_path.to_owned(),
                    },
                );
            }
        }
    }

    #[cfg(target_pointer_width = "64")]
    if cstr!("/system/bin/linker64").exists() {
        let lib64 = system
            .children()
            .map(|c| c.entry("lib64".to_string()).or_insert_with(FsNode::new_dir));
        if let Some(FsNode::Directory { children, .. }) = lib64 {
            let bin_path = cstr::buf::default()
                .join_path(get_magisk_tmp())
                .join_path("magisk");

            children.insert(
                name.to_string(),
                FsNode::File {
                    src: bin_path.to_owned(),
                },
            );
        }
    }
}

fn upgrade_modules() -> LoggedResult<()> {
    let mut upgrade = Directory::open(cstr!(MODULEUPGRADE)).silent()?;
    let root = Directory::open(cstr!(MODULEROOT))?;
    while let Some(e) = upgrade.read()? {
        if !e.is_dir() {
            continue;
        }
        let module_name = e.name();
        let mut disable = false;
        // Cleanup old module if exists
        if root.contains_path(module_name) {
            let module = root.open_as_dir_at(module_name)?;
            // If the old module is disabled, we need to also disable the new one
            disable = module.contains_path(cstr!("disable"));
            module.remove_all()?;
            root.unlink_at(module_name, UnlinkatFlags::RemoveDir)?;
        }
        info!("Upgrade / New module: {module_name}");
        e.rename_to(&root, module_name)?;
        if disable {
            let path = cstr::buf::default()
                .join_path(module_name)
                .join_path("disable");
            let _ = root.open_as_file_at(
                &path,
                OFlag::O_RDONLY | OFlag::O_CREAT | OFlag::O_CLOEXEC,
                0,
            )?;
        }
    }
    upgrade.remove_all()?;
    cstr!(MODULEUPGRADE).remove()?;
    Ok(())
}

fn for_each_module(mut func: impl FnMut(&DirEntry) -> LoggedResult<()>) -> LoggedResult<()> {
    let mut root = Directory::open(cstr!(MODULEROOT))?;
    while let Some(ref e) = root.read()? {
        if e.is_dir() && e.name() != ".core" {
            func(e)?;
        }
    }
    Ok(())
}

pub fn disable_modules() {
    for_each_module(|e| {
        let dir = e.open_as_dir()?;
        dir.open_as_file_at(
            cstr!("disable"),
            OFlag::O_RDONLY | OFlag::O_CREAT | OFlag::O_CLOEXEC,
            0,
        )?;
        Ok(())
    })
    .log_ok();
}

fn run_uninstall_script(module_name: &Utf8CStr) {
    let script = cstr::buf::default()
        .join_path(MODULEROOT)
        .join_path(module_name)
        .join_path("uninstall.sh");
    exec_script(&script);
}

pub fn remove_modules() {
    for_each_module(|e| {
        let dir = e.open_as_dir()?;
        if dir.contains_path(cstr!("uninstall.sh")) {
            run_uninstall_script(e.name());
        }
        Ok(())
    })
    .log_ok();
    cstr!(MODULEROOT).remove_all().log_ok();
}

fn collect_modules(zygisk_enabled: bool, open_zygisk: bool) -> Vec<ModuleInfo> {
    let mut modules = Vec::new();

    #[allow(unused_mut)] // It's possible that z32 and z64 are unused
    for_each_module(|e| {
        let name = e.name();
        let dir = e.open_as_dir()?;
        if dir.contains_path(cstr!("remove")) {
            info!("{name}: remove");
            if dir.contains_path(cstr!("uninstall.sh")) {
                run_uninstall_script(name);
            }
            dir.remove_all()?;
            e.unlink()?;
            return Ok(());
        }
        dir.unlink_at(cstr!("update"), UnlinkatFlags::NoRemoveDir)
            .ok();
        if dir.contains_path(cstr!("disable")) {
            return Ok(());
        }

        let mut z32 = -1;
        let mut z64 = -1;

        let is_zygisk = dir.contains_path(cstr!("zygisk"));

        if zygisk_enabled {
            fn open_fd_safe(dir: &Directory, name: &Utf8CStr) -> i32 {
                dir.open_as_file_at(name, OFlag::O_RDONLY | OFlag::O_CLOEXEC, 0)
                    .log()
                    .map(IntoRawFd::into_raw_fd)
                    .unwrap_or(-1)
            }

            if open_zygisk && is_zygisk {
                #[cfg(target_arch = "arm")]
                {
                    z32 = open_fd_safe(&dir, cstr!("zygisk/armeabi-v7a.so"));
                }
                #[cfg(target_arch = "aarch64")]
                {
                    z32 = open_fd_safe(&dir, cstr!("zygisk/armeabi-v7a.so"));
                    z64 = open_fd_safe(&dir, cstr!("zygisk/arm64-v8a.so"));
                }
                #[cfg(target_arch = "x86")]
                {
                    z32 = open_fd_safe(&dir, cstr!("zygisk/x86.so"));
                }
                #[cfg(target_arch = "x86_64")]
                {
                    z32 = open_fd_safe(&dir, cstr!("zygisk/x86.so"));
                    z64 = open_fd_safe(&dir, cstr!("zygisk/x86_64.so"));
                }
                #[cfg(target_arch = "riscv64")]
                {
                    z64 = open_fd_safe(&dir, cstr!("zygisk/riscv64.so"));
                }
                dir.unlink_at(cstr!("zygisk/unloaded"), UnlinkatFlags::NoRemoveDir)
                    .ok();
            }
        } else {
            // Ignore zygisk modules when zygisk is not enabled
            if is_zygisk {
                info!("{name}: ignore");
                return Ok(());
            }
        }
        modules.push(ModuleInfo {
            name: name.to_string(),
            z32,
            z64,
        });
        Ok(())
    })
    .log_ok();

    // Directory read order is filesystem dependent; sort by module id so that
    // module collection, script execution and file precedence (the first
    // module providing a file wins) are deterministic across boots.
    modules.sort_by(|a, b| a.name.cmp(&b.name));

    if zygisk_enabled && open_zygisk {
        let mut use_memfd = true;
        let mut convert_to_memfd = |fd: i32| -> i32 {
            if fd < 0 {
                return fd;
            }
            if use_memfd {
                let memfd = unsafe {
                    libc::syscall(
                        libc::SYS_memfd_create,
                        raw_cstr!("jit-cache"),
                        libc::MFD_CLOEXEC,
                    ) as i32
                };
                if memfd >= 0 {
                    unsafe {
                        if libc::sendfile(memfd, fd, ptr::null_mut(), i32::MAX as usize) < 0 {
                            libc::close(memfd);
                        } else {
                            libc::close(fd);
                            return memfd;
                        }
                    }
                }
                // Some error occurred, don't try again
                use_memfd = false;
            }
            fd
        };

        modules.iter_mut().for_each(|m| {
            m.z32 = convert_to_memfd(m.z32);
            m.z64 = convert_to_memfd(m.z64);
        });
    }

    modules
}

impl MagiskD {
    pub fn handle_modules(&self) {
        setup_module_mount();
        upgrade_modules().ok();

        let zygisk = self.zygisk_enabled.load(Ordering::Acquire);
        let modules = collect_modules(zygisk, false);
        exec_module_scripts(cstr!("post-fs-data"), &modules);

        // Recollect modules (module scripts could remove itself)
        let modules = collect_modules(zygisk, true);
        self.apply_modules(&modules);

        self.module_list.set(modules).ok();
    }

    fn apply_modules(&self, module_list: &[ModuleInfo]) {
        let mut system = FsNode::new_dir();

        // Create buffers for paths
        let mut buf1 = cstr::buf::dynamic(256);
        let mut buf2 = cstr::buf::dynamic(256);
        let mut buf3 = cstr::buf::dynamic(256);

        let mut paths = ModulePaths::new(&mut buf1, &mut buf2, &mut buf3);

        // Step 1: Create virtual filesystem tree
        //
        // In this step, there is zero logic applied during tree construction; we simply collect and
        // record the union of all module filesystem trees under each of their /system directory.

        for info in module_list {
            let mut paths = paths.set_module(&info.name);

            // Read props
            let prop = paths.append("system.prop");
            if prop.module().exists() {
                load_prop_file(prop.module());
            }
            drop(prop);

            // Check whether skip mounting
            let skip = paths.append("skip_mount");
            if skip.module().exists() {
                continue;
            }
            drop(skip);

            // Double check whether the system folder exists
            let sys = paths.append("system");
            if sys.module().exists() {
                info!("{}: loading module files", &info.name);
                system.collect(sys).log_ok();
            }
        }

        // Step 2: Inject custom files
        //
        // Magisk provides some built-in functionality that requires augmenting the filesystem.
        // We expose several cmdline tools (e.g. su) into PATH, and the zygisk shared library
        // has to also be added into the default LD_LIBRARY_PATH for code injection.
        // We directly inject file nodes into the virtual filesystem tree we built in the previous
        // step, treating Magisk just like a special "module".

        if get_magisk_tmp() != "/sbin" || get_path_env().split(":").all(|s| s != "/sbin") {
            inject_magisk_bins(&mut system, self.is_emulator);
        }

        // Handle zygisk
        if self.zygisk_enabled.load(Ordering::Acquire) {
            let mut zygisk = self.zygisk.lock();
            zygisk.set_prop();
            inject_zygisk_bins(&zygisk.lib_name, &mut system);
        }

        // Step 3: Extract all supported read-only partition roots
        //
        // For simplicity and backwards compatibility on older Android versions, when constructing
        // Magisk modules, we always assume that there is only a single read-only partition mounted
        // at /system. However, on modern Android there are actually multiple read-only partitions
        // mounted at their respective paths. We need to extract these subtrees out of the main
        // tree and treat them as individual trees.

        let mut roots = BTreeMap::new(); /* mapOf(partition_name -> FsNode) */
        if let FsNode::Directory { children, .. } = &mut system {
            for dir in SECONDARY_READ_ONLY_PARTITIONS {
                // Only treat these nodes as root iff it is actually a directory in rootdir
                if let Ok(attr) = dir.get_attr()
                    && attr.is_dir()
                {
                    let name = dir.trim_start_matches('/');
                    if let Some(root) = children.remove(name) {
                        roots.insert(name, root);
                    }
                }
            }
        }
        roots.insert("system", system);

        // Prefer clean OverlayFS views (mountinfo root "/") for module
        // content; unhandled nodes fall back to Magic Mount below.
        apply_overlay_mounts(&mut roots);

        drop(paths);
        let mut paths = MountPaths::new(&mut buf1, &mut buf2);

        for (dir, mut root) in roots {
            // Step 4: Convert virtual filesystem tree into concrete operations
            //
            // Compare the virtual filesystem tree we constructed against the real filesystem
            // structure on-device to generate a series of "operations".
            // The "core" of the logic is to decide which directories need to be rebuilt in the
            // tmpfs worker directory, and real sub-nodes need to be mirrored inside it.

            let paths = paths.append(dir);
            root.commit(paths, true).log_ok();
        }
    }
}
