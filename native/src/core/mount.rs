use crate::consts::{MODULEROOT, intl_path};
use crate::ffi::{get_magisk_tmp, resolve_preinit_dir, switch_mnt_ns};
use crate::resetprop::get_prop;
use base::{
    FsPathBuilder, LibcReturn, LoggedResult, MountInfo, ResultExt, Utf8CStr, Utf8CStrBuf, cstr,
    debug, info, libc, parse_mount_info, warn,
};
use libc::{c_uint, dev_t, major};
use nix::mount::MsFlags;
use nix::sys::stat::{Mode, SFlag, mknod};
use num_traits::AsPrimitive;
use std::cmp::Ordering::{Greater, Less};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

// Linux allocated devices: 240-254 are reserved for LOCAL/EXPERIMENTAL use.
const DYNAMIC_MAJOR_MIN: u32 = 240;
const DYNAMIC_MAJOR_MAX: u32 = 254;

pub fn setup_preinit_dir() {
    let magisk_tmp = get_magisk_tmp();

    // Mount preinit directory
    let dev_path = cstr::buf::new::<64>()
        .join_path(magisk_tmp)
        .join_path(intl_path("device/preinit"));
    if let Ok(attr) = dev_path.get_attr()
        && attr.st.st_mode & libc::S_IFMT as c_uint == libc::S_IFBLK.as_()
    {
        // DO NOT mount the block device directly, as we do not know the flags and configs
        // to properly mount the partition; mounting block devices directly as rw could cause
        // crashes if the filesystem driver is crap (e.g. some broken F2FS drivers).
        // What we do instead is to scan through the current mountinfo and find a pre-existing
        // mount point mounting our desired partition, and then bind mount the target folder.
        let preinit_dev = attr.st.st_rdev;
        let mnt_path = cstr::buf::default()
            .join_path(magisk_tmp)
            .join_path(intl_path("preinit"));
        for info in parse_mount_info("self") {
            if info.root == "/" && info.device == preinit_dev {
                if !info.fs_option.split(',').any(|s| s == "rw") {
                    // Only care about rw mounts
                    continue;
                }
                let mut target = info.target;
                let target = Utf8CStr::from_string(&mut target);
                let mut preinit_dir = resolve_preinit_dir(target);
                let preinit_dir = Utf8CStr::from_string(&mut preinit_dir);
                let r = || -> LoggedResult<()> {
                    preinit_dir.mkdir(0o700)?;
                    mnt_path.mkdirs(0o755)?;
                    mnt_path.remove().ok();
                    mnt_path.create_symlink_to(preinit_dir)?;
                    Ok(())
                }();
                if r.is_ok() {
                    info!("* Found preinit dir: {}", preinit_dir);
                    return;
                }
            }
        }
    }

    warn!("mount: preinit dir not found");
}

pub fn setup_module_mount() {
    // Bind remount module root to clear nosuid
    let module_mnt = cstr::buf::default()
        .join_path(get_magisk_tmp())
        .join_path(intl_path("modules"));
    let _ = || -> LoggedResult<()> {
        module_mnt.mkdir(0o755)?;
        cstr!(MODULEROOT).bind_mount_to(&module_mnt, false)?;
        module_mnt.remount_mount_point_flags(MsFlags::MS_RDONLY)?;
        Ok(())
    }();
}

pub fn clean_mounts() {
    let magisk_tmp = get_magisk_tmp();

    let mut buf = cstr::buf::default();

    let module_mnt = buf.append_path(magisk_tmp).append_path(intl_path("modules"));
    module_mnt.unmount().log_ok();
    buf.clear();

    let worker_dir = buf.append_path(magisk_tmp).append_path(intl_path("worker"));
    let _ = || -> LoggedResult<()> {
        worker_dir.set_mount_private(true)?;
        worker_dir.unmount()?;
        Ok(())
    }();
}

// when partitions have the same fs type, the order is:
// - data: it has sufficient space and can be safely written
// - cache: size is limited, but still can be safely written
// - klogdump: available on some Smartisan devices and can be safely written
// - metadata: size is limited, and it might cause unexpected behavior if written
// - persist: it's the last resort, as it's dangerous to write to it
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum PartId {
    Data,
    Cache,
    Klogdump,
    Metadata,
    Persist,
}

enum EncryptType {
    None,
    Block,
    File,
    Metadata,
}

pub fn find_preinit_device() -> String {
    let encrypt_type = if get_prop(cstr!("ro.crypto.state")) != "encrypted" {
        EncryptType::None
    } else if get_prop(cstr!("ro.crypto.type")) == "block" {
        EncryptType::Block
    } else if get_prop(cstr!("ro.crypto.metadata.enabled")) == "true" {
        EncryptType::Metadata
    } else {
        EncryptType::File
    };

    let mut matched_info = parse_mount_info("self")
        .into_iter()
        .filter_map(|info| {
            if info.root != "/" || !info.source.starts_with('/') || info.source.contains("/dm-") {
                return None;
            }
            match info.fs_type.as_str() {
                "ext4" | "f2fs" => (),
                _ => return None,
            }
            if !info.fs_option.split(',').any(|s| s == "rw") {
                return None;
            }
            let path = Path::new(&info.source).parent()?;
            if !path.ends_with("by-name") && !path.ends_with("block") {
                return None;
            }
            // use device major number to filter out device-mapper
            let maj = major(info.device as dev_t) as u32;
            if (DYNAMIC_MAJOR_MIN..=DYNAMIC_MAJOR_MAX).contains(&maj)
                && !info.source.contains("/vd")
                && !info.source.contains("/by-name/")
            {
                return None;
            }
            // take data iff it's not encrypted or file-based encrypted without metadata
            // other partitions are always taken
            match info.target.as_str() {
                "/persist" | "/mnt/vendor/persist" => Some((PartId::Persist, info)),
                "/metadata" => Some((PartId::Metadata, info)),
                "/klogdump" => Some((PartId::Klogdump, info)),
                "/cache" => Some((PartId::Cache, info)),
                "/data" => Some((PartId::Data, info))
                    .take_if(|_| matches!(encrypt_type, EncryptType::None | EncryptType::File)),
                _ => None,
            }
        })
        .collect::<Vec<_>>();

    if matched_info.is_empty() {
        return String::new();
    }

    let (_, preinit_info, _) = matched_info.select_nth_unstable_by(
        0,
        |(ap, MountInfo { fs_type: at, .. }), (bp, MountInfo { fs_type: bt, .. })| match (
            ap,
            bp,
            at.as_str() == "ext4",
            bt.as_str() == "ext4",
        ) {
            // metadata is not affected by f2fs kernel bug
            (PartId::Metadata, _, _, true) | (_, PartId::Metadata, true, _) => ap.cmp(bp),
            // otherwise, take ext4 f2fs because f2fs has a kernel bug that causes kernel panic
            (_, _, true, false) => Less,
            (_, _, false, true) => Greater,
            // if both has the same fs type, compare the mount point
            _ => ap.cmp(bp),
        },
    );
    let info = &preinit_info.1;
    let mut target = info.target.clone();
    let mut preinit_dir = resolve_preinit_dir(Utf8CStr::from_string(&mut target));
    if unsafe { libc::getuid() } == 0
        && let Ok(tmp) = std::env::var("MAGISKTMP")
        && !tmp.is_empty()
    {
        let mut buf = cstr::buf::default();
        let mirror_dir = buf.append_path(&tmp).append_path(intl_path("preinit"));
        let preinit_dir = Utf8CStr::from_string(&mut preinit_dir);
        let _ = || -> LoggedResult<()> {
            preinit_dir.mkdirs(0o700)?;
            mirror_dir.mkdirs(0o755)?;
            mirror_dir.unmount().ok();
            mirror_dir.remove().ok();
            mirror_dir.create_symlink_to(preinit_dir)?;
            Ok(())
        }();
        if std::env::var_os("MAKEDEV").is_some() {
            buf.clear();
            let dev_path = buf.append_path(&tmp).append_path(intl_path("device/preinit"));
            mknod(
                dev_path.as_utf8_cstr(),
                SFlag::S_IFBLK,
                Mode::from_bits_truncate(0o600),
                info.device as dev_t,
            )
            .check_os_err("mknod", Some(dev_path), None)
            .log_ok();
        }
    }
    Path::new(&info.source)
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or_default()
        .to_string()
}

// Real read-only partition paths that modules can overlay. Magisk mirrors
// directories it has to augment by mounting a tmpfs skeleton onto them.
fn is_real_partition_path(target: &str) -> bool {
    const PARTITIONS: [&str; 4] = ["/system", "/vendor", "/product", "/system_ext"];
    PARTITIONS.iter().any(|p| {
        target == *p || (target.starts_with(p) && target.as_bytes().get(p.len()) == Some(&b'/'))
    })
}

fn is_under(path: &str, prefix: &str) -> bool {
    path == prefix || (path.starts_with(prefix) && path.as_bytes().get(prefix.len()) == Some(&b'/'))
}

// Directories where Magisk injects its own runtime (su, magisk, resetprop,
// zygisk libraries). Mounts at or below these paths must be removed for
// denylisted apps.
fn is_magisk_runtime_dir(target: &str) -> bool {
    const RUNTIME_DIRS: [&str; 12] = [
        "/system/bin",
        "/system/xbin",
        "/system/sbin",
        "/system/lib",
        "/system/lib64",
        "/vendor/bin",
        "/vendor/lib",
        "/vendor/lib64",
        "/product/bin",
        "/product/lib",
        "/product/lib64",
        "/system_ext/bin",
    ];
    RUNTIME_DIRS.iter().any(|dir| is_under(target, dir))
}

// Identify every mount that Magisk itself created. The internal tmpfs source
// names are randomized, so match on mount structure instead of a fixed
// "magisk" string:
//  - bind mounts of module content / the module mount point (root starts
//    with /adb/modules)
//  - anything mounted inside the Magisk tmpfs directory
//  - tmpfs views created by Magic Mount. The worker tmpfs uses a random
//    source name and appears as several mount views whose root is the
//    overlaid target path (e.g. root=/system/fonts, target=/system/fonts).
fn is_magisk_mount(info: &MountInfo) -> bool {
    if info.root.starts_with("/adb/modules") {
        return true;
    }
    let tmp = get_magisk_tmp().as_str();
    if !tmp.is_empty() && is_under(&info.target, tmp) {
        return true;
    }
    if info.fs_type == "tmpfs" {
        if info.source != "tmpfs" && info.source != "none" {
            return true;
        }
        if info.root == info.target && info.root != "/" && is_real_partition_path(&info.target) {
            return true;
        }
    }
    // OverlayFS views carrying Magisk runtime injections (su, magisk, zygisk
    // libs) in PATH/library directories must be unmounted from ungranted app
    // namespaces just like the old Magic Mount tmpfs workers.
    info.fs_type == "overlay" && is_magisk_runtime_dir(&info.target)
}

// Mounts whose root field starts with /adb/modules and which are bound into
// /apex reveal the source module path in /proc/self/mountinfo (e.g. an
// isolated process spawned from an app zygote sees
// root=/adb/modules/zygisk_lsposed/bin/dex2oat64). These binds are runtime
// details of the installing module (such as LSPosed replacing dex2oat) and
// are never needed inside unprivileged app namespaces, so they are unmounted
// unconditionally. Module content mounts under /system, /vendor, ... (fonts,
// theme overlays) are untouched so they keep working.
pub(crate) fn is_revealing_module_mount(info: &MountInfo) -> bool {
    info.root.starts_with("/adb/modules") && info.target.starts_with("/apex/")
}

// Magisk's module root is bind-mounted at /adb/modules inside its tmpfs, while
// the physical path is /data/adb/modules. Treat both spellings as equivalent so
// a user hiding either one also matches mount records using the other.
fn hide_path_aliases(path: &str) -> Vec<String> {
    let mut aliases = vec![path.to_string()];
    if let Some(rest) = path.strip_prefix("/adb/") {
        aliases.push(format!("/data/adb/{rest}"));
    } else if let Some(rest) = path.strip_prefix("/data/adb/") {
        aliases.push(format!("/adb/{rest}"));
    }
    aliases
}

fn hide_path_matches(path: &str, hide_paths: &[&str]) -> bool {
    if hide_paths.is_empty() || !path.starts_with('/') {
        return false;
    }
    let aliases = hide_path_aliases(path);
    hide_paths.iter().any(|hide| {
        let hide = hide.trim_end_matches('/');
        if hide.is_empty() || !hide.starts_with('/') {
            return false;
        }
        // Strict path-prefix matching only. Substring matching would let a
        // broad hide path such as "/bin" or "/adb" hit unrelated mounts,
        // including Magisk's own su injection layer, and silently kill root.
        aliases.iter().any(|p| is_under(p.as_str(), hide))
    })
}

// Mounts that provide su / magisk binaries must never be unmounted due to
// hide_paths or root-token cleanup. Denylisted apps still lose them via the
// dedicated is_magisk_mount() branch in revert_unmount.
pub(crate) fn is_root_runtime_mount(info: &MountInfo) -> bool {
    let tmp = get_magisk_tmp();
    if !tmp.is_empty() && is_under(&info.target, tmp.as_str()) {
        return true;
    }
    is_magisk_runtime_dir(&info.target)
        && matches!(info.fs_type.as_str(), "overlay" | "tmpfs")
}

// OverlayFS records expose every layer in the mount options. A lowerdir such as
// /adb/modules/... reveals module paths even when the mount root is "/".
fn mount_option_paths(info: &MountInfo) -> Vec<&str> {
    let mut out = Vec::new();
    for opt in info.fs_option.split(',') {
        if let Some((key, val)) = opt.split_once('=')
            && matches!(key, "lowerdir" | "upperdir" | "workdir")
        {
            for part in val.split(':') {
                if part.starts_with('/') {
                    out.push(part);
                }
            }
        }
    }
    out
}

fn contains_root_token(path: &str) -> bool {
    path.contains("/adb/modules") || path.contains("/data/adb")
}

/// Any mount record that leaks a root-managed path token in its root, source
/// or overlay layer options. This is the direct signal used by detectors for
/// "root-managed mount token" and "isolated process mount" checks.
pub(crate) fn is_root_token_mount(info: &MountInfo) -> bool {
    if is_root_runtime_mount(info) {
        return false;
    }
    contains_root_token(&info.root)
        || contains_root_token(&info.source)
        || mount_option_paths(info)
            .iter()
            .any(|p| contains_root_token(p))
}

/// Whether any user-configured hidden path matches this mount record, ignoring
/// the runtime mount exemption (checked by callers). Any absolute directory is
/// supported, not just /data/adb.
pub(crate) fn matches_hidden_path(info: &MountInfo, hide_paths: &[&str]) -> bool {
    if hide_paths.is_empty() {
        return false;
    }
    hide_path_matches(&info.root, hide_paths)
        || hide_path_matches(&info.target, hide_paths)
        || hide_path_matches(&info.source, hide_paths)
        || mount_option_paths(info)
            .iter()
            .any(|p| hide_path_matches(p, hide_paths))
}

fn is_hidden_path(info: &MountInfo, hide_paths: &[&str]) -> bool {
    !is_root_runtime_mount(info) && matches_hidden_path(info, hide_paths)
}

/// Mounts that expose a root-managed token (root=/adb/modules..., overlay
/// lowerdir=/data/adb/...) or explicitly match a user-configured hidden path.
pub(crate) fn is_exposed_mount(info: &MountInfo, hide_paths: &[&str]) -> bool {
    is_revealing_module_mount(info) || is_root_token_mount(info) || is_hidden_path(info, hide_paths)
}

// Decide which mounts must be removed from a denylisted app's mount namespace.
// Magisk's own runtime mounts and root-token exposing records are removed;
// neutral module content mounts stay so themes/fonts keep working unless the
// user explicitly hides their directory via hide_paths.
fn should_unmount_mount(
    info: &MountInfo,
    magisk_tmp: &str,
    hide_paths: &[&str],
    include_runtime: bool,
) -> bool {
    if is_root_runtime_mount(info) && !include_runtime {
        return false;
    }
    // Never unmount the Magisk tmpfs itself; su and magisk binaries live on it.
    if !magisk_tmp.is_empty() && info.target != magisk_tmp && is_under(&info.target, magisk_tmp) {
        return true;
    }
    if is_revealing_module_mount(info) || is_root_token_mount(info) || is_hidden_path(info, hide_paths) {
        return true;
    }
    include_runtime && is_magisk_runtime_dir(&info.target) && is_magisk_mount(info)
}

// Newline-joined hide path list for C++ callers living in the daemon (or any
// other root process) that cannot query the database themselves.
pub fn get_hide_paths_rs() -> String {
    crate::daemon::MAGISKD
        .get()
        .map(|d| d.get_hide_paths_str())
        .unwrap_or_default()
}

pub fn revert_unmount(pid: i32, hide_paths: &str) {
    unmount_app_exposures(pid, hide_paths, true);
}

/// Apply only user-configured hidden paths and root-token scrub for apps that
/// are NOT on the denylist, so su stays available for normal authorization
/// while arbitrary hidden directories are still masked from every app.
pub fn revert_hidden_paths(pid: i32, hide_paths: &str) {
    if hide_paths.trim().is_empty() {
        return;
    }
    unmount_app_exposures(pid, hide_paths, false);
}

fn unmount_app_exposures(pid: i32, hide_paths: &str, include_runtime: bool) {
    let hide_paths: Vec<&str> = hide_paths
        .lines()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();

    if pid > 0 {
        if switch_mnt_ns(pid) != 0 {
            return;
        }
        debug!("denylist: handling PID=[{}]", pid);
    }

    let mut targets = Vec::new();
    let magisk_tmp = get_magisk_tmp();
    let magisk_tmp = magisk_tmp.as_str();

    // Whitelist semantics: unmount only Magisk runtime/root-token mounts and
    // user hidden paths, keeping neutral module content mounts in place.
    for info in parse_mount_info("self") {
        if should_unmount_mount(&info, magisk_tmp, &hide_paths, include_runtime) {
            targets.push(info.target);
        } else if is_magisk_mount(&info) {
            debug!("denylist: keeping module mount ({})", info.target);
        }
    }

    if targets.is_empty() {
        return;
    }

    let mut prev: Option<PathBuf> = None;
    targets.sort();
    targets.retain(|target| {
        if let Some(prev) = &prev
            && Path::new(target).starts_with(prev)
        {
            return false;
        }
        prev = Some(PathBuf::from(target.clone()));
        true
    });

    for mut target in targets {
        let target = Utf8CStr::from_string(&mut target);
        if target.unmount().is_ok() {
            debug!("denylist: Unmounted ({})", target);
        }
    }
}
