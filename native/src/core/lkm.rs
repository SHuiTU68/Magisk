// Loadable kernel module support for the OverlayFS mount backend.
//
// The companion module (native/lkm/overlay_hide.ko) provides the kernel side
// of the overlay backend:
//   - statfs f_type spoofing: records the real filesystem magic of every
//     read-only partition before it gets overlaid, and rewrites the overlay
//     superblock's s_magic afterwards so statfs()/statvfs() on /system and
//     friends do not report "overlayfs".
//   - mount entry hiding: filters /proc/*/mounts, /proc/*/mountinfo and
//     /proc/*/mountstats lines that mention the randomized staging directory.
//
// Modules are loaded with finit_module() from /data/adb/lkm. Any failure is
// non-fatal: the caller falls back to Magic Mount when the kernel module is
// unavailable, since without it neither f_type nor mount entries would be
// concealed.

use base::{info, libc, raw_cstr, warn};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::path::Path;
use std::sync::OnceLock;

const LKM_DIR: &str = "/data/adb/lkm";
const PREFERRED_KO: &str = "overlay_hide.ko";
const CTL_PATH: &str = "/proc/ovl_hide";

// finit_module() syscall numbers per architecture. Not all libc crate
// revisions expose SYS_finit_module for the Android targets we build for.
#[cfg(target_arch = "aarch64")]
const SYS_FINIT_MODULE: libc::c_long = 273;
#[cfg(target_arch = "arm")]
const SYS_FINIT_MODULE: libc::c_long = 379;
#[cfg(target_arch = "x86")]
const SYS_FINIT_MODULE: libc::c_long = 350;
#[cfg(target_arch = "x86_64")]
const SYS_FINIT_MODULE: libc::c_long = 313;
#[cfg(target_arch = "riscv64")]
const SYS_FINIT_MODULE: libc::c_long = 273;

// The randomized staging directory of the current boot, published for
// denylist unmount handling once the overlay backend has mounted modules.
static STAGING_DIR: OnceLock<String> = OnceLock::new();

pub fn set_staging(path: &str) {
    let _ = STAGING_DIR.set(path.to_string());
}

pub fn staging() -> Option<&'static str> {
    STAGING_DIR.get().map(|s| s.as_str())
}

fn ctl_alive() -> bool {
    Path::new(CTL_PATH).exists()
}

pub fn load_overlay_ko() -> bool {
    // The control interface existing is the source of truth: the module may
    // already be loaded (e.g. packed into the boot image by an installer, or
    // finit_module already succeeded earlier this boot).
    if ctl_alive() {
        return true;
    }

    let dir = Path::new(LKM_DIR);
    if !dir.is_dir() {
        return false;
    }

    let mut kos: Vec<String> = Vec::new();
    let preferred = format!("{LKM_DIR}/{PREFERRED_KO}");
    if Path::new(&preferred).is_file() {
        kos.push(preferred);
    }
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().is_some_and(|x| x == "ko") {
                let s = p.to_string_lossy().into_owned();
                if !kos.contains(&s) {
                    kos.push(s);
                }
            }
        }
    }

    for ko in kos {
        let Ok(f) = File::open(&ko) else { continue };
        let ret =
            unsafe { libc::syscall(SYS_FINIT_MODULE, f.as_raw_fd(), raw_cstr!(""), 0u64) };
        if ret == 0 {
            info!("lkm: loaded kernel module {ko}");
            return ctl_alive();
        }
        warn!(
            "lkm: finit_module({ko}) failed: {}",
            std::io::Error::last_os_error()
        );
    }
    ctl_alive()
}

fn ctl_write(cmd: &str) {
    if let Ok(mut f) = OpenOptions::new().write(true).open(CTL_PATH) {
        let _ = f.write_all(cmd.as_bytes());
        let _ = f.write_all(b"\n");
    }
}

// Record the real f_type of a partition before it is overlaid
pub fn record_statfs(path: &str) {
    ctl_write(&format!("record {path}"));
}

// Spoof the overlay superblock's s_magic with the recorded value
pub fn apply_statfs(path: &str) {
    ctl_write(&format!("apply {path}"));
}

// Hide every mount entry mentioning the staging directory
pub fn hide_marker(marker: &str) {
    ctl_write(&format!("hide {marker}"));
}
