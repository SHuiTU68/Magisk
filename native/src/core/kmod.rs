//! Kernel module (.ko) loader for Magisk.
//!
//! Enabled Magisk modules can ship kernel modules inside their `kernel/`
//! directory (`/data/adb/modules/<id>/kernel/`). During `post-fs-data`,
//! after the safe mode check but before any module scripts are executed,
//! magiskd scans that directory for enabled modules and loads the modules
//! through `finit_module`, so that module scripts and early services can
//! make use of them. Disabling or removing the Magisk module also stops
//! its kernel modules from being loaded; in safe mode nothing is loaded.
//!
//! Loading order and parameters are controlled by an optional
//! `modules.load` file using the same convention as Android's vendor_boot
//! / vendor_dlkm images: one entry per line, `#` starts a comment, and the
//! first token is the `.ko` file name while everything after it is passed
//! to the kernel as module parameters:
//!
//! ```text
//! # load dependencies first
//! foo.ko
//! bar.ko debug=1
//! ```
//!
//! If `modules.load` does not exist, all `*.ko` files in the directory are
//! loaded in alphabetical order without parameters. Placing a file named
//! `disable` inside `kernel/` disables loading for that module.
//!
//! Note that loading kernel modules is subject to kernel restrictions:
//! the kernel must be built with `CONFIG_MODULES`, module signing / version
//! magic / modversions must match, and the caller needs `CAP_SYS_MODULE`.
//!
//! The repository also ships a companion kernel module `avc_spoof.ko`
//! (see `tools/avc_spoof`), which disguises SELinux AVC denial records
//! raised by the Magisk domain as `priv_app`. Its state is controlled
//! through the `/sys/module/avc_spoof/parameters/enabled` sysfs node and
//! persisted in the Magisk database (`avc_spoof` setting) so that
//! magiskd can restore it on boot.

use crate::consts::MODULEROOT;
use base::{error, info, warn};
use std::ffi::CString;
use std::fs::{self, File};
use std::io::Error as IoError;
use std::os::fd::AsRawFd;
use std::path::Path;

use base::libc;

const MODULE_KO_DIR: &str = "kernel";
const LOAD_LIST: &str = "modules.load";
const DISABLE_FILE: &str = "disable";

struct KoEntry {
    name: String,
    params: String,
}

enum LoadOutcome {
    Loaded,
    AlreadyLoaded,
}

impl KoEntry {
    fn new(name: &str, params: &str) -> Self {
        KoEntry {
            name: name.to_string(),
            params: params.trim().to_string(),
        }
    }
}

fn is_valid_ko_name(name: &str) -> bool {
    !name.is_empty()
        && name.ends_with(".ko")
        && !name.starts_with('.')
        && !name.contains('/')
        && !name.contains('\\')
}

/// Parse a `modules.load` file. Returns `None` if the file cannot be read.
fn parse_load_list(path: &Path) -> Option<Vec<KoEntry>> {
    let content = fs::read_to_string(path).ok()?;
    let mut entries = Vec::new();
    for (lineno, line) in content.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (name, params) = match line.split_once(char::is_whitespace) {
            Some((name, params)) => (name, params),
            None => (line, ""),
        };
        if !is_valid_ko_name(name) {
            warn!(
                "{}: ignoring invalid entry on line {}: {}",
                path.display(),
                lineno + 1,
                name
            );
            continue;
        }
        entries.push(KoEntry::new(name, params));
    }
    Some(entries)
}

/// Collect all `*.ko` files in `dir`, sorted by file name.
fn scan_ko_files(dir: &Path) -> Vec<KoEntry> {
    let mut names = Vec::new();
    if let Ok(rd) = fs::read_dir(dir) {
        for entry in rd.flatten() {
            let file_name = entry.file_name();
            let name = match file_name.to_str() {
                Some(name) => name,
                None => continue,
            };
            if !is_valid_ko_name(name) {
                continue;
            }
            if entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
                names.push(name.to_string());
            }
        }
    }
    names.sort();
    names.into_iter().map(|name| KoEntry::new(&name, "")).collect()
}

fn try_load(path: &Path, params: &str) -> Result<LoadOutcome, String> {
    let file = File::open(path).map_err(|e| format!("open failed: {e}"))?;
    let params = CString::new(params).map_err(|_| "invalid module parameters".to_string())?;
    let ret = unsafe {
        libc::syscall(
            libc::SYS_finit_module,
            file.as_raw_fd(),
            params.as_ptr(),
            0,
        )
    };
    if ret == 0 {
        return Ok(LoadOutcome::Loaded);
    }
    let err = IoError::last_os_error();
    match err.raw_os_error() {
        Some(libc::EEXIST) => Ok(LoadOutcome::AlreadyLoaded),
        Some(code) => {
            let hint = match code {
                libc::EPERM | libc::EACCES => {
                    " (missing CAP_SYS_MODULE or blocked by SELinux)"
                }
                libc::EKEYREJECTED => " (module signature rejected by the kernel)",
                libc::ENOEXEC => " (invalid module or kernel version mismatch)",
                libc::ENOSYS => " (kernel built without module support)",
                _ => "",
            };
            Err(format!("{err}{hint}"))
        }
        None => Err(err.to_string()),
    }
}

fn load_entries(dir: &Path, entries: &[KoEntry], label: &str) {
    for entry in entries {
        let path = dir.join(&entry.name);
        if !path.is_file() {
            error!("{label}: {} not found", entry.name);
            continue;
        }
        match try_load(&path, &entry.params) {
            Ok(LoadOutcome::Loaded) => {
                info!("{label}: loaded kernel module {}", entry.name);
            }
            Ok(LoadOutcome::AlreadyLoaded) => {
                info!("{label}: kernel module {} already loaded", entry.name);
            }
            Err(e) => {
                error!("{label}: failed to load {}: {e}", entry.name);
            }
        }
    }
}

fn load_dir(dir: &Path, label: &str) {
    if !dir.is_dir() {
        return;
    }
    if dir.join(DISABLE_FILE).exists() {
        info!("{label}: disabled, skip loading kernel modules");
        return;
    }
    let list = dir.join(LOAD_LIST);
    let entries = if list.is_file() {
        match parse_load_list(&list) {
            Some(entries) => entries,
            None => {
                error!("{label}: failed to read {LOAD_LIST}");
                return;
            }
        }
    } else {
        scan_ko_files(dir)
    };
    if entries.is_empty() {
        return;
    }
    info!("{label}: loading kernel modules");
    load_entries(dir, &entries, label);
}

/// Load kernel modules shipped in the `kernel/` directory of enabled modules.
pub fn load_kernel_modules() {
    let root = Path::new(MODULEROOT);
    let mut modules = Vec::new();
    if let Ok(rd) = fs::read_dir(root) {
        for entry in rd.flatten() {
            if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                continue;
            }
            let file_name = entry.file_name();
            let name = match file_name.to_str() {
                Some(name) => name,
                None => continue,
            };
            if name == ".core" {
                continue;
            }
            let mdir = entry.path();
            if mdir.join(DISABLE_FILE).exists() || mdir.join("remove").exists() {
                continue;
            }
            modules.push(name.to_string());
        }
    }
    modules.sort();
    for name in modules {
        let dir = root.join(&name).join(MODULE_KO_DIR);
        if dir.is_dir() {
            load_dir(&dir, &format!("{name}/{MODULE_KO_DIR}"));
        }
    }
}

/// Manually load a single kernel module, used by `magisk --load-ko`.
pub fn load_ko_manual(path: &str, params: &str) -> i32 {
    let file = Path::new(path);
    if !file.is_file() {
        eprintln!("{path}: not a regular file");
        return 1;
    }
    match try_load(file, params) {
        Ok(LoadOutcome::Loaded) => {
            println!("{path}: loaded");
            0
        }
        Ok(LoadOutcome::AlreadyLoaded) => {
            println!("{path}: already loaded");
            0
        }
        Err(e) => {
            eprintln!("{path}: {e}");
            1
        }
    }
}

const AVC_SPOOF_PARAM: &str = "/sys/module/avc_spoof/parameters/enabled";
const AVC_SPOOF_KO: &str = "avc_spoof.ko";

fn write_avc_spoof_param(enable: bool) -> Result<(), String> {
    fs::write(AVC_SPOOF_PARAM, if enable { "1" } else { "0" })
        .map_err(|e| format!("failed to write {AVC_SPOOF_PARAM}: {e}"))
}

/// Query whether the `avc_spoof` kernel module is loaded and enabled.
/// Returns `None` when the module is not loaded.
pub fn avc_spoof_status() -> Option<bool> {
    let content = fs::read_to_string(AVC_SPOOF_PARAM).ok()?;
    match content.trim() {
        "Y" | "y" | "1" => Some(true),
        "N" | "n" | "0" => Some(false),
        _ => None,
    }
}

fn find_avc_spoof_ko() -> Option<std::path::PathBuf> {
    let root = Path::new(MODULEROOT);
    let mut modules = Vec::new();
    if let Ok(rd) = fs::read_dir(root) {
        for entry in rd.flatten() {
            if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                continue;
            }
            let file_name = entry.file_name();
            let name = match file_name.to_str() {
                Some(name) => name,
                None => continue,
            };
            if name == ".core" {
                continue;
            }
            let mdir = entry.path();
            if mdir.join(DISABLE_FILE).exists() || mdir.join("remove").exists() {
                continue;
            }
            modules.push(name.to_string());
        }
    }
    modules.sort();
    for name in modules {
        let ko = root.join(&name).join(MODULE_KO_DIR).join(AVC_SPOOF_KO);
        if ko.is_file() {
            return Some(ko);
        }
    }
    None
}

/// Enable or disable AVC log spoofing. When enabling and the module is not
/// loaded yet, try to load `avc_spoof.ko` from an enabled module's
/// `kernel/` directory first.
pub fn set_avc_spoof(enable: bool) -> Result<(), String> {
    if avc_spoof_status().is_some() {
        return write_avc_spoof_param(enable);
    }
    if !enable {
        // Not loaded means nothing is spoofed already.
        return Ok(());
    }
    let ko = find_avc_spoof_ko().ok_or_else(|| {
        format!(
            "{AVC_SPOOF_KO} is not loaded and was not found in any enabled module's {MODULE_KO_DIR}/ directory"
        )
    })?;
    match try_load(&ko, "enabled=1") {
        Ok(LoadOutcome::Loaded) | Ok(LoadOutcome::AlreadyLoaded) => {
            info!("avc_spoof: loaded {}", ko.display());
            match avc_spoof_status() {
                Some(true) => Ok(()),
                Some(false) => write_avc_spoof_param(true),
                None => Err(format!(
                    "loaded {} but {AVC_SPOOF_PARAM} is missing",
                    ko.display()
                )),
            }
        }
        Err(e) => Err(format!("failed to load {}: {e}", ko.display())),
    }
}

/// Restore the persisted AVC spoof setting during post-fs-data.
pub fn apply_avc_spoof(enable: bool) {
    if avc_spoof_status().is_none() {
        if enable {
            warn!(
                "avc_spoof: enabled in settings but the kernel module is not loaded; place {AVC_SPOOF_KO} in a module's {MODULE_KO_DIR}/ directory"
            );
        }
        return;
    }
    match write_avc_spoof_param(enable) {
        Ok(()) => info!("avc_spoof: {}", if enable { "enabled" } else { "disabled" }),
        Err(e) => error!("avc_spoof: {e}"),
    }
}
