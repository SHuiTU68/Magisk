use crate::consts::{MODULEROOT, MODULEUPGRADE, intl_path};
use crate::daemon::MagiskD;
use crate::ffi::{ModuleInfo, exec_module_scripts, exec_script, get_magisk_tmp};
use crate::mount::setup_module_mount;
use crate::resetprop::load_prop_file;
use base::{
    DirEntry, Directory, FsPathBuilder, LoggedResult, MountInfo, OsResult, ResultExt,
    SilentLogExt, Utf8CStr, Utf8CStrBuf, Utf8CString, WalkResult, clone_attr, cstr, debug, error,
    info, libc, parse_mount_info, raw_cstr, warn,
};
use nix::fcntl::OFlag;
use nix::mount::MsFlags;
use nix::sys::stat::{Mode, SFlag, mknod};
use nix::unistd::UnlinkatFlags;
use std::collections::BTreeMap;
use std::os::fd::IntoRawFd;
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
// namespace. We instead mount one read-only OverlayFS view per modified
// directory, using the module directories directly as lower layers:
//
//   overlay on /system/fonts
//     lowerdir=<staging>/m/<module>/system/fonts:/system/fonts
//
// The mountinfo root of an OverlayFS mount is "/", so the exposed root token
// disappears while fonts/themes keep working everywhere (including DenyList
// and isolated processes). Runtime-only files (su/magisk/zygisk) are copied
// into the tiny upper layer so Magic Mount is not used for overlaid dirs.
// Any failure transparently falls back to the original Magic Mount path.
// ---------------------------------------------------------------------------

const OVERLAY_SKIP_ROOTS: [&str; 5] = [
    "/system", "/product", "/vendor", "/system_ext", "/data",
];

const OVERLAY_DATA_STAGING_BASE: &str = "/data/adb/.magisk_overlay";
static OVERLAY_DATA_CLEANED: AtomicBool = AtomicBool::new(false);

fn cleanup_overlay_data_staging() {
    if !OVERLAY_DATA_CLEANED.swap(true, Ordering::AcqRel) {
        Utf8CString::from(OVERLAY_DATA_STAGING_BASE.to_string())
            .remove_all()
            .ok();
    }
}

fn overlay_kernel_supported() -> bool {
    std::fs::read_to_string("/proc/filesystems")
        .map(|s| {
            s.lines()
                .any(|line| line.split_whitespace().last() == Some("overlay"))
        })
        .unwrap_or(false)
}

fn overlay_fs_type(path: &str) -> Option<String> {
    parse_mount_info("self")
        .into_iter()
        .find_map(|info| (info.target == path).then_some(info.fs_type))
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

struct OverlayStaging {
    root: String,
    modules_link: String,
}

impl OverlayStaging {
    // Actually mount a tiny OverlayFS using the candidate staging directory as
    // upper/work. This catches kernels where overlayfs exists but refuses a
    // tmpfs upper layer (missing d_type/xattr support), so callers can switch
    // to the ext4 staging fallback instead of failing every module directory.
    fn probe(root: &str) -> bool {
        let probe = format!("{root}/probe");
        let probe_c = Utf8CString::from(probe.clone());
        if probe_c.mkdirs(0o700).is_err() {
            return false;
        }
        let lower = format!("{probe}/l");
        let upper = format!("{probe}/u");
        let work = format!("{probe}/w");
        let merged = format!("{probe}/m");
        let mut ok = true;
        for dir in [&lower, &upper, &work, &merged] {
            let dir_c = Utf8CString::from(dir.clone());
            if dir_c.mkdirs(0o700).is_err() {
                ok = false;
                break;
            }
        }
        if ok {
            let mut data = format!("lowerdir={lower},upperdir={upper},workdir={work}");
            let data_c = Utf8CStr::from_string(&mut data);
            let mut merged_s = merged.clone();
            let merged_c = Utf8CStr::from_string(&mut merged_s);
            let flags = MsFlags::MS_RDONLY | MsFlags::MS_NOSUID | MsFlags::MS_NODEV;
            ok = nix::mount::mount(
                Some(cstr!("overlay")),
                merged_c,
                Some(cstr!("overlay")),
                flags,
                Some(data_c),
            )
            .is_ok();
            if ok {
                ok = merged_c.unmount().is_ok();
            }
        }
        if probe_c.remove_all().is_err() {
            ok = false;
        }
        ok
    }

    fn prepare(root: &str) -> Option<Self> {
        let root_c = Utf8CString::from(root.to_string());
        if root_c.mkdirs(0o755).is_err() {
            return None;
        }
        if !Self::probe(root) {
            root_c.remove_all().ok();
            return None;
        }
        let link = format!("{root}/m");
        let link_c = Utf8CString::from(link.clone());
        let target = Utf8CString::from(MODULEROOT);
        if link_c.create_symlink_to(&target).is_err() {
            root_c.remove_all().ok();
            return None;
        }
        Some(OverlayStaging {
            root: root.to_string(),
            modules_link: link,
        })
    }

    fn create() -> Option<Self> {
        if !overlay_kernel_supported() {
            return None;
        }
        let mut seed = [0u8; 4];
        if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
            use std::io::Read;
            let _ = f.read_exact(&mut seed);
        }
        let val = u32::from_le_bytes(seed) & 0xFFFFFF;
        let name = format!("my_{val:06x}");
        let fallback_base = format!(
            "{}/{}",
            get_magisk_tmp().as_str(),
            intl_path("overlay")
        );
        let tmpfs_candidates = [
            format!("/mnt/vendor/{name}"),
            format!("{fallback_base}/{name}"),
        ];
        for root in tmpfs_candidates {
            if let Some(staging) = Self::prepare(&root) {
                cleanup_overlay_data_staging();
                info!("overlay: using tmpfs staging directory {}", staging.root);
                return Some(staging);
            }
        }

        // tmpfs staging failed overlayfs upperdir validation; fall back to the
        // ext4-backed /data partition instead of giving up on overlayfs.
        let data_fs = overlay_fs_type("/data");
        match data_fs.as_deref() {
            Some("ext4") | Some("f2fs") => {
                cleanup_overlay_data_staging();
                let base_c = Utf8CString::from(OVERLAY_DATA_STAGING_BASE.to_string());
                if base_c.mkdirs(0o700).is_ok() {
                    let root = format!("{OVERLAY_DATA_STAGING_BASE}/{name}");
                    if let Some(staging) = Self::prepare(&root) {
                        info!(
                            "overlay: tmpfs staging unsupported, using {} staging directory {}",
                            data_fs.as_deref().unwrap_or("data"),
                            staging.root
                        );
                        return Some(staging);
                    }
                }
            }
            Some(fs) => {
                warn!(
                    "overlay: tmpfs upper unsupported and /data is {fs}, not ext4; falling back to Magic Mount"
                );
            }
            None => {
                warn!(
                    "overlay: tmpfs upper unsupported and /data not found; falling back to Magic Mount"
                );
            }
        }
        None
    }

    fn layer_path(&self, layer: &str) -> String {
        let norm = overlay_normalize_path(layer);
        match norm.strip_prefix(MODULEROOT) {
            Some(rest) => format!("{}{rest}", self.modules_link),
            None => norm,
        }
    }
}

fn overlay_node_has_deep_replace(node: &FsNode, is_root: bool) -> bool {
    let FsNode::Directory { children, .. } = node else {
        return false;
    };
    for (name, child) in children {
        if name == ".replace" {
            if !is_root {
                return true;
            }
        } else if overlay_node_has_deep_replace(child, false) {
            return true;
        }
    }
    false
}

fn overlay_node_needs_upper(node: &FsNode, module_mnt_prefix: &str) -> bool {
    let FsNode::Directory { children, .. } = node else {
        return false;
    };
    for (name, child) in children {
        if name == ".replace" {
            continue;
        }
        match child {
            FsNode::Directory { .. } => {
                if overlay_node_needs_upper(child, module_mnt_prefix) {
                    return true;
                }
            }
            FsNode::File { src } => {
                if !src.as_str().starts_with(module_mnt_prefix) {
                    return true;
                }
            }
            FsNode::MagiskLink | FsNode::Whiteout => return true,
            FsNode::Symlink { .. } => {}
        }
    }
    false
}

fn overlay_create_whiteout(path: &str) -> bool {
    let mut p = path.to_string();
    let p_c = Utf8CStr::from_string(&mut p);
    mknod(
        p_c,
        SFlag::S_IFCHR,
        Mode::from_bits_truncate(0o600),
        0,
    )
    .is_ok()
}

fn overlay_ensure_dir(upper: &str, real: &str) -> bool {
    let upper_c = Utf8CString::from(upper.to_string());
    if upper_c.mkdirs(0o700).is_err() {
        return false;
    }
    if std::fs::symlink_metadata(real).is_ok() {
        let mut r = real.to_string();
        let mut u = upper.to_string();
        let r_c = Utf8CStr::from_string(&mut r);
        let u_c = Utf8CStr::from_string(&mut u);
        clone_attr(r_c, u_c).log_ok();
    }
    true
}

fn overlay_mount_flags(real: &str) -> MsFlags {
    let mut flags = MsFlags::MS_RDONLY | MsFlags::MS_NOSUID | MsFlags::MS_NODEV;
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
    next_id: usize,
    mounted: Vec<String>,
}

impl OverlayMounter<'_> {
    fn can_mount(&self, real: &str, node: &FsNode) -> bool {
        let FsNode::Directory { layers, .. } = node else {
            return false;
        };
        if layers.is_empty() || OVERLAY_SKIP_ROOTS.contains(&real) {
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
        if overlay_node_has_deep_replace(node, true) {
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

    fn materialize(
        &self,
        node: &FsNode,
        real: &str,
        upper: &str,
    ) -> bool {
        let FsNode::Directory { children, .. } = node else {
            return true;
        };
        for (name, child) in children {
            if name == ".replace" {
                continue;
            }
            let child_real = format!("{real}/{name}");
            let child_upper = format!("{upper}/{name}");
            match child {
                FsNode::Directory { .. } => {
                    if overlay_node_needs_upper(child, &self.module_mnt_prefix) {
                        if !overlay_ensure_dir(&child_upper, &child_real) {
                            return false;
                        }
                        if !self.materialize(child, &child_real, &child_upper) {
                            return false;
                        }
                    }
                }
                FsNode::File { src } => {
                    if src.as_str().starts_with(&self.module_mnt_prefix) {
                        continue;
                    }
                    if !overlay_ensure_dir(upper, real) {
                        return false;
                    }
                    let mut u = child_upper.clone();
                    let dest = Utf8CStr::from_string(&mut u);
                    if src.copy_to(dest).is_err() {
                        return false;
                    }
                    if std::fs::symlink_metadata(&child_real).is_ok() {
                        let mut r = child_real.clone();
                        let r_c = Utf8CStr::from_string(&mut r);
                        clone_attr(r_c, dest).log_ok();
                    }
                }
                FsNode::MagiskLink => {
                    if !overlay_ensure_dir(upper, real) {
                        return false;
                    }
                    let target = if name == "supolicy" {
                        Utf8CString::from("./magiskpolicy")
                    } else {
                        Utf8CString::from("./magisk")
                    };
                    let mut u = child_upper.clone();
                    let u_c = Utf8CStr::from_string(&mut u);
                    if u_c.create_symlink_to(&target).is_err() {
                        return false;
                    }
                }
                FsNode::Whiteout => {
                    if !overlay_ensure_dir(upper, real) {
                        return false;
                    }
                    if !overlay_create_whiteout(&child_upper) {
                        return false;
                    }
                }
                FsNode::Symlink { .. } => {}
            }
        }
        true
    }

    fn mount_overlay(&mut self, real: &str, node: &FsNode) -> bool {
        let FsNode::Directory { children, layers } = node else {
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
        if lower_dirs.is_empty() {
            return false;
        }
        let root_replace = children.contains_key(".replace");
        if !root_replace {
            lower_dirs.push(real.to_string());
        }

        let id = self.next_id;
        self.next_id += 1;
        let upper = format!("{}/u{id}", self.staging.root);
        let work = format!("{}/w{id}", self.staging.root);
        let upper_c = Utf8CString::from(upper.clone());
        if upper_c.mkdirs(0o700).is_err() {
            return false;
        }
        let work_c = Utf8CString::from(work.clone());
        if work_c.mkdirs(0o700).is_err() {
            upper_c.remove_all().ok();
            return false;
        }
        let mut real_s = real.to_string();
        let real_c = Utf8CStr::from_string(&mut real_s);
        clone_attr(real_c, &upper_c).log_ok();

        let mut ok = true;
        if root_replace {
            ok = overlay_create_whiteout(&format!("{upper}/.replace"));
        }
        if ok {
            ok = self.materialize(node, real, &upper);
        }
        if !ok {
            upper_c.remove_all().ok();
            work_c.remove_all().ok();
            return false;
        }

        let data = format!(
            "lowerdir={},upperdir={},workdir={}",
            lower_dirs.join(":"),
            upper,
            work
        );
        let mut data_s = data;
        let data_c = Utf8CStr::from_string(&mut data_s);
        let flags = overlay_mount_flags(real);
        if nix::mount::mount(
            Some(cstr!("overlay")),
            real_c,
            Some(cstr!("overlay")),
            flags,
            Some(data_c),
        )
        .is_err()
        {
            upper_c.remove_all().ok();
            work_c.remove_all().ok();
            return false;
        }
        info!("overlay: mounted module content on {real}");
        self.mounted.push(real.to_string());
        true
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
    let mut mounter = OverlayMounter {
        staging,
        existing_targets: &existing_targets,
        module_mnt_prefix,
        next_id: 0,
        mounted: Vec::new(),
    };
    for (dir, root) in roots.iter_mut() {
        let real = format!("/{dir}");
        mounter.walk(&real, root);
    }
    if mounter.mounted.is_empty() {
        // Nothing overlaid; clean up the unused staging directory.
        let stage_root = mounter.staging.root.clone();
        Utf8CString::from(stage_root).remove_all().ok();
    } else {
        info!(
            "overlay: {} directory view(s) overlaid, Magic Mount handles the rest",
            mounter.mounted.len()
        );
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

        // Inject applet symlinks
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
