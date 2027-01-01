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
//! Additional kernel modules placed in `/data/adb/magisk/kernel/` or
//! `/data/adb/magisk/` are loaded as well. Modules that are already present
//! in `/proc/modules` are skipped, and `~` names are normalised the same way
//! the kernel does (`-` becomes `_`).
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
//! the kernel must be built with `CONFIG_MODULES`, module signing may be
//! enforced, and the caller needs `CAP_SYS_MODULE`. When a module was built
//! for the same kernel major.minor but a different minor release, the loader
//! follows the KernelSU/APatch approach: the module image is placed in an
//! anonymous `memfd` file and passed to `finit_module` from memory, undefined
//! symbols are bound against `/proc/kallsyms`, and the load ignores vermagic
//! and modversions; modules built for a different major.minor are rejected.
//! `/proc/kallsyms` is read once and cached for all module loads.
//!
//! Command line:
//!
//! ```text
//! magisk load FILE [PARAMS...]   load a module (name looked up in the
//!                                search directories when FILE is not a path)
//! magisk load --list             list loaded and available modules
//! magisk load --unload MODULE    unload a loaded module
//! ```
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
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::OnceLock;

use base::libc;

const MODULE_KO_DIR: &str = "kernel";
const LOAD_LIST: &str = "modules.load";
const DISABLE_FILE: &str = "disable";
const PROC_MODULES: &str = "/proc/modules";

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

/// `finit_module` flags understood by the kernel module loader. They let a
/// GKI kernel module built for a different minor release (e.g. a DDK-built
/// `kernelpatch.ko` with vermagic `6.6.127-...`) load on `6.6.118-...`.
const MODULE_INIT_IGNORE_MODVERSIONS: libc::c_ulong = 1;
const MODULE_INIT_IGNORE_VERMAGIC: libc::c_ulong = 2;
const MODULE_INIT_FORCE_FLAGS: libc::c_ulong =
    MODULE_INIT_IGNORE_MODVERSIONS | MODULE_INIT_IGNORE_VERMAGIC;

const ELF_MAGIC: [u8; 4] = *b"\x7fELF";
const SHT_SYMTAB: u32 = 2;
const SHN_ABS: u16 = 0xfff1;

#[derive(Clone, Copy)]
struct ElfSection {
    sh_type: u32,
    sh_offset: u64,
    sh_size: u64,
    sh_link: u32,
    sh_entsize: u64,
}

fn read_u16_le(buf: &[u8], off: usize) -> Option<u16> {
    let b = buf.get(off..off.checked_add(2)?)?;
    Some(u16::from_le_bytes([b[0], b[1]]))
}

fn read_u32_le(buf: &[u8], off: usize) -> Option<u32> {
    let b = buf.get(off..off.checked_add(4)?)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn read_u64_le(buf: &[u8], off: usize) -> Option<u64> {
    let b = buf.get(off..off.checked_add(8)?)?;
    Some(u64::from_le_bytes([
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
    ]))
}

fn cstr_from(buf: &[u8], off: usize) -> Option<String> {
    let rest = buf.get(off..)?;
    let end = rest.iter().position(|b| *b == 0)?;
    Some(String::from_utf8_lossy(&rest[..end]).into_owned())
}

/// Parse the section headers of an ELF64 little-endian relocatable module.
fn elf_sections(buf: &[u8]) -> Option<Vec<(String, ElfSection)>> {
    if buf.len() < 64 || buf[..4] != ELF_MAGIC || buf[4] != 2 || buf[5] != 1 {
        return None;
    }
    let shoff = usize::try_from(read_u64_le(buf, 0x28)?).ok()?;
    let shentsize = usize::from(read_u16_le(buf, 0x3a)?);
    let shnum = usize::from(read_u16_le(buf, 0x3c)?);
    let shstrndx = usize::from(read_u16_le(buf, 0x3e)?);
    if shentsize < 64 || shnum == 0 || shstrndx >= shnum {
        return None;
    }
    let read_section = |idx: usize| -> Option<ElfSection> {
        let base = shoff.checked_add(idx.checked_mul(shentsize)?)?;
        if base.checked_add(64)? > buf.len() {
            return None;
        }
        Some(ElfSection {
            sh_type: read_u32_le(buf, base + 4)?,
            sh_offset: read_u64_le(buf, base + 0x18)?,
            sh_size: read_u64_le(buf, base + 0x20)?,
            sh_link: read_u32_le(buf, base + 0x28)?,
            sh_entsize: read_u64_le(buf, base + 0x38)?,
        })
    };
    let shstr = read_section(shstrndx)?;
    let str_off = usize::try_from(shstr.sh_offset).ok()?;
    let str_size = usize::try_from(shstr.sh_size).ok()?;
    let strtab = buf.get(str_off..str_off.checked_add(str_size)?)?;
    let mut sections = Vec::with_capacity(shnum);
    for i in 0..shnum {
        let base = shoff.checked_add(i.checked_mul(shentsize)?)?;
        let name_off = read_u32_le(buf, base)? as usize;
        let name = cstr_from(strtab, name_off).unwrap_or_default();
        sections.push((name, read_section(i)?));
    }
    Some(sections)
}

fn module_vermagic(buf: &[u8]) -> Option<String> {
    let sections = elf_sections(buf)?;
    let (_, modinfo) = sections.iter().find(|(name, _)| name == ".modinfo")?;
    let off = usize::try_from(modinfo.sh_offset).ok()?;
    let size = usize::try_from(modinfo.sh_size).ok()?;
    let data = buf.get(off..off.checked_add(size)?)?;
    for entry in data.split(|b| *b == 0) {
        if entry.starts_with(b"vermagic=") {
            return Some(
                String::from_utf8_lossy(&entry[b"vermagic=".len()..])
                    .trim()
                    .to_string(),
            );
        }
    }
    None
}

/// Cached contents of `/proc/kallsyms`. Reading it is expensive, so keep a
/// single copy for every module load performed by this process.
fn kallsyms_text() -> &'static str {
    static KALLSYMS: OnceLock<String> = OnceLock::new();
    KALLSYMS.get_or_init(|| fs::read_to_string("/proc/kallsyms").unwrap_or_default())
}

/// Resolve the given symbol names against `/proc/kallsyms`.
fn kallsyms_addresses(
    names: &std::collections::HashSet<String>,
) -> std::collections::HashMap<String, u64> {
    let mut map = std::collections::HashMap::new();
    for line in kallsyms_text().lines() {
        let mut fields = line.split_whitespace();
        let (Some(addr), Some(_kind), Some(name)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if !names.contains(name) || map.contains_key(name) {
            continue;
        }
        let Ok(addr) = u64::from_str_radix(addr, 16) else {
            continue;
        };
        if addr != 0 {
            map.insert(name.to_string(), addr);
        }
    }
    map
}

/// Bind undefined module symbols to kernel addresses from `/proc/kallsyms`
/// by marking them `SHN_ABS`, the same trick KernelSU/APatch use to load
/// modules that reference non-exported symbols.
fn bind_undefined_symbols(buf: &[u8]) -> Result<(Vec<u8>, usize, Vec<String>), String> {
    let sections = elf_sections(buf)
        .ok_or_else(|| "not a 64-bit little-endian ELF module".to_string())?;
    let (_, symtab) = sections
        .iter()
        .find(|(_, s)| s.sh_type == SHT_SYMTAB)
        .ok_or_else(|| "module has no symbol table".to_string())?;
    let strtab_sec = sections
        .get(symtab.sh_link as usize)
        .map(|(_, s)| *s)
        .ok_or_else(|| "module symbol table has no string table".to_string())?;
    let sym_off = usize::try_from(symtab.sh_offset)
        .map_err(|_| "symbol table offset overflow".to_string())?;
    let sym_size = usize::try_from(symtab.sh_size)
        .map_err(|_| "symbol table size overflow".to_string())?;
    let entsize = if symtab.sh_entsize == 0 {
        24
    } else {
        usize::try_from(symtab.sh_entsize)
            .map_err(|_| "symbol entry size overflow".to_string())?
    };
    let sym_end = sym_off
        .checked_add(sym_size)
        .ok_or_else(|| "symbol table range overflow".to_string())?;
    if entsize < 24 || sym_end > buf.len() {
        return Err("invalid module symbol table".to_string());
    }
    let str_off = usize::try_from(strtab_sec.sh_offset)
        .map_err(|_| "string table offset overflow".to_string())?;
    let str_size = usize::try_from(strtab_sec.sh_size)
        .map_err(|_| "string table size overflow".to_string())?;
    let str_end = str_off
        .checked_add(str_size)
        .ok_or_else(|| "string table range overflow".to_string())?;
    let strtab = buf
        .get(str_off..str_end)
        .ok_or_else(|| "invalid module string table".to_string())?;

    let mut targets: std::collections::HashMap<String, Vec<usize>> =
        std::collections::HashMap::new();
    for i in 1..(sym_size / entsize) {
        let entry = sym_off + i * entsize;
        let st_name = read_u32_le(buf, entry)
            .ok_or_else(|| "truncated module symbol table".to_string())? as usize;
        let st_shndx = read_u16_le(buf, entry + 6)
            .ok_or_else(|| "truncated module symbol table".to_string())?;
        if st_shndx != 0 || st_name == 0 {
            continue;
        }
        let Some(name) = cstr_from(strtab, st_name) else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        targets.entry(name).or_default().push(entry);
    }

    if targets.is_empty() {
        return Ok((buf.to_vec(), 0, Vec::new()));
    }

    let names: std::collections::HashSet<String> = targets.keys().cloned().collect();
    let resolved = kallsyms_addresses(&names);

    let mut out = buf.to_vec();
    let mut bound = 0usize;
    let mut unresolved = Vec::new();
    for (name, entries) in targets {
        if let Some(&addr) = resolved.get(&name) {
            for entry in entries {
                out[entry + 6..entry + 8].copy_from_slice(&SHN_ABS.to_le_bytes());
                out[entry + 8..entry + 16].copy_from_slice(&addr.to_le_bytes());
                bound += 1;
            }
        } else {
            unresolved.push(name);
        }
    }
    unresolved.sort();
    Ok((out, bound, unresolved))
}

/// Call `finit_module(2)` on an open module fd and map errors to messages.
fn finit_fd_result(
    fd: libc::c_int,
    params: &str,
    flags: libc::c_ulong,
) -> Result<LoadOutcome, (Option<i32>, String)> {
    let params = CString::new(params)
        .map_err(|_| (None, "invalid module parameters".to_string()))?;
    let ret = unsafe {
        libc::syscall(
            libc::SYS_finit_module,
            fd,
            params.as_ptr(),
            flags,
        )
    };
    if ret == 0 {
        return Ok(LoadOutcome::Loaded);
    }
    let err = IoError::last_os_error();
    let code = err.raw_os_error();
    match code {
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
            Err((Some(code), format!("{err}{hint}")))
        }
        None => Err((None, err.to_string())),
    }
}

/// Stage the module image in a temporary file and load it from there. Only
/// used when `memfd_create` is unavailable or blocked.
fn finit_module_tempfile(
    bytes: &[u8],
    params: &str,
    flags: libc::c_ulong,
) -> Result<LoadOutcome, (Option<i32>, String)> {
    use std::os::fd::AsRawFd;
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let tmp = Path::new("/data/adb/magisk").join(format!(
        ".kload-{}-{}.ko",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    fs::write(&tmp, bytes)
        .map_err(|e| (e.raw_os_error(), format!("cannot write temporary module: {e}")))?;
    let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    let result = match File::open(&tmp) {
        Ok(file) => finit_fd_result(file.as_raw_fd(), params, flags),
        Err(e) => Err((e.raw_os_error(), format!("open failed: {e}"))),
    };
    let _ = fs::remove_file(&tmp);
    result
}

/// Load a module image entirely from memory: `memfd_create` + `finit_module`.
/// Like KernelSU / APatch, no file has to exist on the filesystem first —
/// the kernel reads the module image straight from the anonymous file.
fn finit_module_mem(
    bytes: &[u8],
    params: &str,
    flags: libc::c_ulong,
) -> Result<LoadOutcome, (Option<i32>, String)> {
    use std::io::Write as IoWrite;
    use std::os::unix::io::FromRawFd;

    let cname = CString::new("magisk_ko")
        .map_err(|_| (None, "invalid memfd name".to_string()))?;
    let fd = unsafe { libc::syscall(libc::SYS_memfd_create, cname.as_ptr(), 0) };
    if fd < 0 {
        return finit_module_tempfile(bytes, params, flags);
    }
    // Take ownership so the fd is closed when `file` goes out of scope.
    let mut file = unsafe { File::from_raw_fd(fd as libc::c_int) };
    if let Err(e) = file.write_all(bytes) {
        return Err((None, format!("cannot write module image: {e}")));
    }
    finit_fd_result(fd as libc::c_int, params, flags)
}

/// Running kernel release string (`uname -r`).
fn kernel_release() -> String {
    let mut uts: libc::utsname = unsafe { std::mem::zeroed() };
    if unsafe { libc::uname(&mut uts) } == 0 {
        let release = unsafe { std::ffi::CStr::from_ptr(uts.release.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        if !release.is_empty() {
            return release;
        }
    }
    if let Ok(release) = fs::read_to_string("/proc/sys/kernel/osrelease") {
        let release = release.trim();
        if !release.is_empty() {
            return release.to_string();
        }
    }
    if let Some(release) = fs::read_to_string("/proc/version")
        .ok()
        .and_then(|version| version.split_whitespace().nth(2).map(str::to_string))
    {
        return release;
    }
    String::new()
}

/// Parse `major.minor` from a kernel release string (e.g. `6.6.118-WanAnH`).
fn parse_kernel_mm(release: &str) -> Option<(u32, u32)> {
    let base = release.split('-').next().unwrap_or(release);
    let mut it = base.split('.');
    let major = it.next()?.parse().ok()?;
    let minor = it.next()?.parse().ok()?;
    Some((major, minor))
}

/// Load a module image from memory, retrying with the KernelSU / APatch
/// force-load strategy when the kernel rejects the vermagic or signature.
fn try_load_bytes(label: &str, bytes: &[u8], params: &str) -> Result<LoadOutcome, String> {
    let (code, first_msg) = match finit_module_mem(bytes, params, 0) {
        Ok(outcome) => return Ok(outcome),
        Err((code, msg)) => (code, msg),
    };
    if !matches!(code, Some(libc::ENOEXEC) | Some(libc::EKEYREJECTED)) {
        return Err(first_msg);
    }

    // Force loading (like KernelSU / APatch) is only allowed when the module
    // was built for the same kernel major.minor as the running kernel.
    let vermagic = module_vermagic(bytes);
    let module_mm = vermagic.as_deref().and_then(parse_kernel_mm);
    let current_mm = parse_kernel_mm(&kernel_release());
    let same_major = matches!((module_mm, current_mm), (Some(a), Some(b)) if a == b);
    if !same_major {
        let detail = match (module_mm, current_mm) {
            (Some((a, b)), Some((c, d))) => format!(
                "module built for {a}.{b}, running kernel {c}.{d}; force-load requires the same kernel major.minor"
            ),
            _ => "module vermagic is missing or unreadable; force-load requires the same kernel major.minor".to_string(),
        };
        return Err(format!("{first_msg}; {detail}"));
    }

    let (bound, bound_count, unresolved) = bind_undefined_symbols(bytes)?;
    match finit_module_mem(&bound, params, MODULE_INIT_FORCE_FLAGS) {
        Ok(outcome) => {
            info!(
                "{label}: force-loaded (vermagic {}; bound {} symbol(s))",
                vermagic.as_deref().unwrap_or("unknown"),
                bound_count
            );
            Ok(outcome)
        }
        Err(e) => {
            let mut detail = format!("{first_msg}; force-load failed: {}", e.1);
            if bound_count > 0 {
                detail.push_str(&format!("; bound {bound_count} symbol(s)"));
            }
            if !unresolved.is_empty() {
                let shown = unresolved.iter().take(10).cloned().collect::<Vec<_>>().join(", ");
                let more = if unresolved.len() > 10 { ", ..." } else { "" };
                detail.push_str(&format!(
                    "; unresolved({}): {shown}{more}",
                    unresolved.len()
                ));
            }
            Err(detail)
        }
    }
}

fn try_load(path: &Path, params: &str) -> Result<LoadOutcome, String> {
    let bytes = fs::read(path).map_err(|e| format!("open failed: {e}"))?;
    try_load_bytes(&path.display().to_string(), &bytes, params)
}

// ---------------------------------------------------------------------------
// Module discovery
// ---------------------------------------------------------------------------

/// Kernel module name as it appears in `/proc/modules` (basename without
/// `.ko`, dashes converted to underscores).
fn module_name_from_file(name: &str) -> String {
    let base = Path::new(name)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(name);
    let base = base.strip_suffix(".ko").unwrap_or(base);
    base.replace('-', "_")
}

/// Modules currently loaded in the kernel: `(name, size)` from `/proc/modules`.
fn proc_modules() -> Vec<(String, usize)> {
    let Ok(content) = fs::read_to_string(PROC_MODULES) else {
        return Vec::new();
    };
    content
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let name = fields.next()?.to_string();
            let size = fields.next()?.parse().unwrap_or(0);
            Some((name, size))
        })
        .collect()
}

fn is_module_loaded(name: &str) -> bool {
    let want = module_name_from_file(name);
    proc_modules().iter().any(|(loaded, _)| *loaded == want)
}

/// `kernel/` directories of all enabled Magisk modules, sorted by module id.
fn module_kernel_dirs() -> Vec<(std::path::PathBuf, String)> {
    let root = Path::new(MODULEROOT);
    let mut modules = Vec::new();
    if let Ok(rd) = fs::read_dir(root) {
        for entry in rd.flatten() {
            if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                continue;
            }
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str() else {
                continue;
            };
            if name == ".core" {
                continue;
            }
            let mdir = entry.path();
            if mdir.join(DISABLE_FILE).exists() || mdir.join("remove").exists() {
                continue;
            }
            let kdir = mdir.join(MODULE_KO_DIR);
            if kdir.is_dir() && !kdir.join(DISABLE_FILE).exists() {
                modules.push((kdir, name.to_string()));
            }
        }
    }
    modules.sort_by(|a, b| a.1.cmp(&b.1));
    modules
}

/// Directories scanned during post-fs-data, in loading order.
fn boot_load_dirs() -> Vec<(std::path::PathBuf, String)> {
    let mut dirs = vec![
        (
            std::path::PathBuf::from("/data/adb/magisk/kernel"),
            "magisk/kernel".to_string(),
        ),
        (
            std::path::PathBuf::from("/data/adb/magisk"),
            "magisk".to_string(),
        ),
    ];
    for (dir, name) in module_kernel_dirs() {
        dirs.push((dir, format!("{name}/{MODULE_KO_DIR}")));
    }
    dirs
}

/// All directories searched when resolving a module name on the command line.
fn module_search_dirs() -> Vec<(std::path::PathBuf, String)> {
    let mut dirs = boot_load_dirs();
    let data = std::path::PathBuf::from("/data");
    if data.is_dir() {
        dirs.push((data, "data".to_string()));
    }
    dirs
}

fn load_entries(dir: &Path, entries: &[KoEntry], label: &str) {
    for entry in entries {
        let path = dir.join(&entry.name);
        if !path.is_file() {
            error!("{label}: {} not found", entry.name);
            continue;
        }
        if is_module_loaded(&entry.name) {
            info!("{label}: kernel module {} already loaded", entry.name);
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

/// Load kernel modules shipped in Magisk-internal directories and in the
/// `kernel/` directory of enabled modules.
pub fn load_kernel_modules() {
    for (dir, label) in boot_load_dirs() {
        if dir.is_dir() {
            load_dir(&dir, &label);
        }
    }
}

// ---------------------------------------------------------------------------
// Command line helpers
// ---------------------------------------------------------------------------

fn resolve_load_path(path: &str) -> Option<std::path::PathBuf> {
    let requested = Path::new(path);
    if requested.is_file() {
        return Some(requested.to_path_buf());
    }
    let base = requested.file_name()?.to_str()?;
    let mut candidates = vec![base.to_string()];
    if !base.ends_with(".ko") {
        candidates.push(format!("{base}.ko"));
    }
    for candidate in candidates {
        for (dir, _) in module_search_dirs() {
            let p = dir.join(&candidate);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// Print loaded modules and every kernel module available to the loader.
pub fn list_ko_cli() -> i32 {
    let loaded = proc_modules();
    println!("loaded ({}):", loaded.len());
    for (name, size) in &loaded {
        println!("  {name} ({size})");
    }
    println!("available:");
    let mut any = false;
    for (dir, _) in module_search_dirs() {
        if !dir.is_dir() {
            continue;
        }
        let mut names: Vec<String> = scan_ko_files(&dir).into_iter().map(|e| e.name).collect();
        names.sort();
        for name in names {
            let suffix = if is_module_loaded(&name) {
                " [loaded]"
            } else {
                ""
            };
            println!("  {}{suffix}", dir.join(&name).display());
            any = true;
        }
    }
    if !any {
        println!("  (none)");
    }
    0
}

/// Load a single kernel module, used by `magisk load FILE [PARAMS...]`.
pub fn load_ko_manual(path: &str, params: &str) -> i32 {
    if path == "--list" || path == "-l" {
        return list_ko_cli();
    }
    if let Some(name) = path.strip_prefix("--unload=") {
        return unload_ko_manual(name);
    }
    if path == "--unload" || path == "-u" {
        return match params.split_whitespace().next() {
            Some(name) => unload_ko_manual(name),
            None => {
                eprintln!("Usage: magisk load --unload MODULE");
                1
            }
        };
    }
    let Some(file) = resolve_load_path(path) else {
        eprintln!("{path}: No such file or directory (os error 2)");
        let dirs = module_search_dirs()
            .iter()
            .map(|(d, _)| d.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        eprintln!("load: kernel module not found; searched directories: {dirs}");
        return 1;
    };
    let display = file.display().to_string();
    match try_load(&file, params) {
        Ok(LoadOutcome::Loaded) => {
            println!("{display}: loaded");
            0
        }
        Ok(LoadOutcome::AlreadyLoaded) => {
            println!("{display}: already loaded");
            0
        }
        Err(e) => {
            eprintln!("{display}: {e}");
            1
        }
    }
}

/// Unload a loaded kernel module by name (`magisk load --unload MODULE`).
pub fn unload_ko_manual(name: &str) -> i32 {
    let modname = module_name_from_file(name);
    let Ok(cname) = CString::new(modname.clone()) else {
        eprintln!("invalid module name");
        return 1;
    };
    let ret = unsafe {
        libc::syscall(
            libc::SYS_delete_module,
            cname.as_ptr(),
            libc::O_NONBLOCK,
        )
    };
    if ret == 0 {
        println!("{modname}: unloaded");
        0
    } else {
        let err = IoError::last_os_error();
        eprintln!("{modname}: {err}");
        1
    }
}

// ---------------------------------------------------------------------------
// AVC spoof (standalone avc_spoof.ko)
// ---------------------------------------------------------------------------

const AVC_SPOOF_PARAM: &str = "/sys/module/avc_spoof/parameters/enabled";
const AVC_SPOOF_KO: &str = "avc_spoof.ko";

fn avc_spoof_param_loaded() -> bool {
    Path::new(AVC_SPOOF_PARAM).exists()
}

fn write_avc_spoof_param(enable: bool) -> Result<(), String> {
    fs::write(AVC_SPOOF_PARAM, if enable { "1" } else { "0" })
        .map_err(|e| format!("failed to write {AVC_SPOOF_PARAM}: {e}"))
}

fn parse_avc_spoof_param(content: &str) -> Option<bool> {
    match content.trim() {
        "Y" | "y" | "1" => Some(true),
        "N" | "n" | "0" => Some(false),
        _ => None,
    }
}

/// Query whether the AVC spoof module is loaded and enabled.
/// Returns `None` when the module is not loaded.
pub fn avc_spoof_status() -> Option<bool> {
    fs::read_to_string(AVC_SPOOF_PARAM)
        .ok()
        .and_then(|content| parse_avc_spoof_param(&content))
}

fn find_avc_spoof_ko() -> Option<std::path::PathBuf> {
    for (dir, _) in module_search_dirs() {
        let ko = dir.join(AVC_SPOOF_KO);
        if ko.is_file() {
            return Some(ko);
        }
    }
    None
}

/// Enable or disable AVC log spoofing. When enabling and `avc_spoof.ko` is
/// not loaded yet, it is loaded from the search directories with
/// `enabled=1`.
pub fn set_avc_spoof(enable: bool) -> Result<(), String> {
    if avc_spoof_param_loaded() {
        return write_avc_spoof_param(enable);
    }
    if !enable {
        // Not loaded means nothing is spoofed already.
        return Ok(());
    }
    if let Some(ko) = find_avc_spoof_ko() {
        match try_load(&ko, "enabled=1") {
            Ok(LoadOutcome::Loaded) | Ok(LoadOutcome::AlreadyLoaded) => {
                info!("avc_spoof: loaded {}", ko.display());
                return match avc_spoof_status() {
                    Some(true) => Ok(()),
                    Some(false) => write_avc_spoof_param(true),
                    None => Err(format!(
                        "loaded {} but {AVC_SPOOF_PARAM} is missing",
                        ko.display()
                    )),
                };
            }
            Err(e) => warn!("avc_spoof: failed to load {}: {e}", ko.display()),
        }
    }
    Err(format!(
        "{AVC_SPOOF_KO} is not loaded; place it in an enabled module's kernel/ directory or /data/adb/magisk"
    ))
}

/// Restore the persisted AVC spoof setting during post-fs-data.
pub fn apply_avc_spoof(enable: bool) {
    if avc_spoof_param_loaded() {
        match write_avc_spoof_param(enable) {
            Ok(()) => info!("avc_spoof: {}", if enable { "enabled" } else { "disabled" }),
            Err(e) => error!("avc_spoof: {e}"),
        }
        return;
    }
    if enable {
        warn!(
            "avc_spoof: enabled in settings but {AVC_SPOOF_KO} is not loaded"
        );
    }
}

/// Entry point for the `load` applet (`magisk load FILE [PARAMS...]`).
pub fn load_ko_applet_main(argc: i32, argv: *mut *mut libc::c_char) -> i32 {
    if argc < 2 || argv.is_null() {
        eprintln!("Usage: load FILE [PARAMS...] | --list | --unload MODULE");
        return 1;
    }
    let read_arg = |idx: i32| -> Option<String> {
        unsafe {
            let ptr = *argv.offset(idx as isize);
            if ptr.is_null() {
                None
            } else {
                Some(std::ffi::CStr::from_ptr(ptr).to_string_lossy().into_owned())
            }
        }
    };
    let Some(first) = read_arg(1) else {
        eprintln!("Usage: load FILE [PARAMS...] | --list | --unload MODULE");
        return 1;
    };
    let mut params = Vec::new();
    for i in 2..argc {
        if let Some(arg) = read_arg(i) {
            params.push(arg);
        }
    }
    load_ko_manual(&first, &params.join(" "))
}
