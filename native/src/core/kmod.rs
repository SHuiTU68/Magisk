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
//! the kernel must be built with `CONFIG_MODULES`, module signing may be
//! enforced, and the caller needs `CAP_SYS_MODULE`. When a module was built
//! for the same kernel major.minor but a different minor release, the loader
//! follows the KernelSU/APatch approach: the module image is placed in an
//! anonymous `memfd` file and passed to `finit_module` from memory, undefined
//! symbols are bound against `/proc/kallsyms`, and the load ignores vermagic
//! and modversions; modules built for a different major.minor are rejected.
//!
//! # KernelPatch LKM support
//!
//! KernelPatch-Next (KPatch-Next-EXP) ships an experimental loadable kernel
//! module backend (`kernelpatch.ko`) that provides the root-only supercall
//! on syscall 45 plus the KPM runtime. The loader recognises it, picks the
//! build matching the running kernel (KMI files are named like
//! `android15-6.6_kernelpatch.ko`), and loads it before any other kernel
//! module so that KPM/KPatch dependent services can use it right away.
//! `kernelpatch.ko` is looked up in `/data/adb/magisk/kp-next`,
//! `/data/adb/magisk`, `/data/adb/magisk/kernel`, the legacy `/data/adb/kp-next`
//! directory and in the `kernel/` directory of every enabled module. The behaviour is
//! persisted in the Magisk database (`kpatch_lkm` setting, default enabled).
//!
//! The repository also ships a companion kernel module `avc_spoof.ko`
//! (see `tools/avc_spoof`), which disguises SELinux AVC denial records
//! raised by the Magisk domain as `priv_app`. Its state is controlled
//! through the `/sys/module/avc_spoof/parameters/enabled` sysfs node and
//! persisted in the Magisk database (`avc_spoof` setting) so that
//! magiskd can restore it on boot.

use crate::consts::MODULEROOT;
use base::{cstr, error, info, warn};
use std::ffi::CString;
use std::fs::{self, File};
use std::io::Error as IoError;
use std::os::unix::fs::PermissionsExt;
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

/// Resolve the given symbol names against `/proc/kallsyms`.
fn kallsyms_addresses(
    names: &std::collections::HashSet<String>,
) -> std::collections::HashMap<String, u64> {
    let mut map = std::collections::HashMap::new();
    let Ok(content) = fs::read_to_string("/proc/kallsyms") else {
        return map;
    };
    for line in content.lines() {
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

fn load_entries(dir: &Path, entries: &[KoEntry], label: &str) {
    for entry in entries {
        if is_kpatch_ko(&entry.name) {
            info!(
                "{label}: skipping {} (handled by the KernelPatch LKM loader)",
                entry.name
            );
            continue;
        }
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

// ---------------------------------------------------------------------------
// KernelPatch (KPatch-Next) LKM support
// ---------------------------------------------------------------------------

const KPATCH_DIR: &str = "/data/adb/magisk";
const KPATCH_SUBDIR: &str = "/data/adb/magisk/kp-next";
const KPATCH_LEGACY_DIR: &str = "/data/adb/kp-next";
const KPATCH_DATA_ROOT: &str = "/data";
const KPATCH_KO_HINT: &str = "using the built-in KernelPatch LKM variants; you may also place kernelpatch.ko or <kmi>_kernelpatch.ko in /data/, /data/adb/magisk/, /data/adb/magisk/kp-next/, /data/adb/magisk/kp-next/kernel/ or an enabled module's kernel/ directory";

// Built-in KernelPatch-Next LKM variants (release 0.13.16). The best match
// for the running kernel is loaded straight from memory (memfd + finit_module)
// so LKM mode works out of the box without shipping a separate Magisk module
// and without extracting anything to /data.
const EMBEDDED_KPATCH_KOS: &[(&str, &[u8])] = &[
    (
        "android12-5.10_kernelpatch.ko",
        include_bytes!("kp_lkm/android12-5.10_kernelpatch.ko"),
    ),
    (
        "android13-5.10_kernelpatch.ko",
        include_bytes!("kp_lkm/android13-5.10_kernelpatch.ko"),
    ),
    (
        "android13-5.15_kernelpatch.ko",
        include_bytes!("kp_lkm/android13-5.15_kernelpatch.ko"),
    ),
    (
        "android14-5.15_kernelpatch.ko",
        include_bytes!("kp_lkm/android14-5.15_kernelpatch.ko"),
    ),
    (
        "android14-6.1_kernelpatch.ko",
        include_bytes!("kp_lkm/android14-6.1_kernelpatch.ko"),
    ),
    (
        "android15-6.6_kernelpatch.ko",
        include_bytes!("kp_lkm/android15-6.6_kernelpatch.ko"),
    ),
    (
        "android16-6.12_kernelpatch.ko",
        include_bytes!("kp_lkm/android16-6.12_kernelpatch.ko"),
    ),
    (
        "android17-6.18_kernelpatch.ko",
        include_bytes!("kp_lkm/android17-6.18_kernelpatch.ko"),
    ),
];

const SUPER_SYSCALL_NR: libc::c_long = 45;
const SUPERCALL_HELLO: libc::c_long = 0x1000;
const SUPERCALL_HELLO_MAGIC: libc::c_long = 0x20262026;
const SUPERCALL_KERNELPATCH_VER: libc::c_long = 0x1008;
const SUPERCALL_KPM_LOAD: libc::c_long = 0x1020;
const SUPERCALL_KPM_CONTROL: libc::c_long = 0x1022;
const SUPERCALL_KPM_NUMS: libc::c_long = 0x1030;
const SUPERCALL_KPM_INFO: libc::c_long = 0x1032;

fn is_kpatch_ko(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".ko") && lower.contains("kernelpatch")
}

/// Issue a KernelPatch supercall. Only the arm64 LKM backend implements the
/// syscall 45 channel; on other architectures none of these calls are made.
fn kp_supercall(cmd: libc::c_long) -> Option<libc::c_long> {
    if !cfg!(target_arch = "aarch64") {
        return None;
    }
    let ret = unsafe { libc::syscall(SUPER_SYSCALL_NR, std::ptr::null::<u8>(), cmd) };
    if ret < 0 {
        None
    } else {
        Some(ret as libc::c_long)
    }
}

/// Marker recording that the KernelPatch LKM we shipped has been loaded in
/// the current boot. The supercall channel is only probed when this marker
/// exists: blindly issuing syscall 45 may reach a foreign in-kernel
/// KernelPatch handler (e.g. a pre-patched kernel) with undefined results.
const KPATCH_LKM_MARKER: &str = "/data/adb/magisk/kp-next/.lkm_active";
const KPATCH_LKM_ERROR_FILE: &str = "/data/adb/magisk/kp-next/.lkm_error";

fn mark_kpatch_lkm_active() {
    if let Some(parent) = Path::new(KPATCH_LKM_MARKER).parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(KPATCH_LKM_MARKER, b"1");
    let _ = fs::remove_file(KPATCH_LKM_ERROR_FILE);
}

fn clear_kpatch_lkm_marker() {
    let _ = fs::remove_file(KPATCH_LKM_MARKER);
}

fn record_kpatch_lkm_error(msg: &str) {
    if let Some(parent) = Path::new(KPATCH_LKM_ERROR_FILE).parent() {
        let _ = fs::create_dir_all(parent);
    }
    let clipped: String = msg.chars().take(1000).collect();
    let _ = fs::write(KPATCH_LKM_ERROR_FILE, clipped.as_bytes());
}

fn clear_kpatch_lkm_error() {
    let _ = fs::remove_file(KPATCH_LKM_ERROR_FILE);
}

/// Last KernelPatch LKM auto-load failure from this boot, if any.
pub fn kpatch_lkm_last_error() -> Option<String> {
    let err = fs::read_to_string(KPATCH_LKM_ERROR_FILE).ok()?;
    let err = err.trim();
    if err.is_empty() {
        None
    } else {
        Some(err.to_string())
    }
}

/// Whether the KernelPatch LKM backend is loaded and its supercall works.
pub fn kpatch_lkm_ready() -> bool {
    if !cfg!(target_arch = "aarch64") {
        return false;
    }
    if !Path::new(KPATCH_LKM_MARKER).exists() {
        return false;
    }
    kp_supercall(SUPERCALL_HELLO) == Some(SUPERCALL_HELLO_MAGIC)
}

fn kpatch_lkm_version() -> Option<String> {
    let ver = kp_supercall(SUPERCALL_KERNELPATCH_VER)? as u32;
    Some(format!(
        "{}.{}.{}",
        (ver >> 16) & 0xff,
        (ver >> 8) & 0xff,
        ver & 0xff
    ))
}

fn kpatch_lkm_kpm_count() -> Option<libc::c_long> {
    kp_supercall(SUPERCALL_KPM_NUMS)
}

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

fn parse_kernel_mm(release: &str) -> Option<(u32, u32)> {
    let base = release.split('-').next().unwrap_or(release);
    let mut it = base.split('.');
    let major = it.next()?.parse().ok()?;
    let minor = it.next()?.parse().ok()?;
    Some((major, minor))
}

/// Whether a module image is built for the same kernel major.minor as the
/// running kernel. Unknown versions return true so the kernel decides.
fn module_mm_matches_running(bytes: &[u8], running_mm: &Option<(u32, u32)>) -> bool {
    let Some(running) = running_mm else {
        return true;
    };
    match module_vermagic(bytes)
        .as_deref()
        .and_then(parse_kernel_mm)
    {
        Some(module_mm) => module_mm == *running,
        None => true,
    }
}

fn parse_android_from_release(release: &str) -> Option<u32> {
    let lower = release.to_ascii_lowercase();
    let pos = lower.find("android")?;
    let rest = &release[pos + "android".len()..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

fn android_version_label() -> Option<u32> {
    if let Some(v) = parse_android_from_release(&kernel_release()) {
        return Some(v);
    }
    // Fall back to the Android release string (e.g. "16" or "16.0").
    let rel = crate::resetprop::get_prop(cstr!("ro.build.version.release"));
    let ver = rel.split('.').next()?.trim().parse::<u32>().ok()?;
    if (10..=30).contains(&ver) {
        Some(ver)
    } else {
        None
    }
}

fn parse_gki_generation(release: &str) -> Option<u32> {
    let lower = release.to_ascii_lowercase();
    let pos = lower.find("android")?;
    let rest = &release[pos + "android".len()..];
    let rest = rest.trim_start_matches(|c: char| c.is_ascii_digit());
    let rest = rest.strip_prefix('-')?;
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse().ok()
    }
}

fn kmi_android_for_mm(major: u32, minor: u32) -> Option<u32> {
    match (major, minor) {
        (6, 1) => Some(14),
        (6, 6) => Some(15),
        (6, 12) => Some(16),
        (6, 18) => Some(17),
        _ => None,
    }
}

/// Detect the GKI KMI name like `android15-6.6` from the running kernel.
/// For 6.x kernels the KMI is determined by the kernel minor version rather
/// than the OS release (e.g. OnePlus Android 17 devices can still run the
/// android15-6.6 KMI).
pub fn detect_kmi() -> Option<String> {
    let release = kernel_release();
    let (major, minor) = parse_kernel_mm(&release)?;
    let android = parse_android_from_release(&release)
        .or_else(|| kmi_android_for_mm(major, minor))
        .or_else(android_version_label)?;
    Some(format!("android{android}-{major}.{minor}"))
}

fn kpatch_name_score(
    name: &str,
    kmi: &Option<String>,
    mm: &Option<(u32, u32)>,
    android: &Option<u32>,
) -> Option<u32> {
    if !is_kpatch_ko(name) {
        return None;
    }
    let lower = name.to_ascii_lowercase();
    let mut score = 10u32;
    if let Some(kmi) = kmi
        && lower.contains(&kmi.to_ascii_lowercase())
    {
        score = score.max(100);
    }
    if let Some((major, minor)) = mm {
        let mm_str = format!("{major}.{minor}");
        if lower.contains(&mm_str) {
            score = score.max(70);
        }
        if let Some(android) = android {
            let a_str = format!("android{android}");
            if lower.contains(&a_str) {
                score = score.max(80);
            }
            if lower.contains(&format!("{a_str}-{mm_str}")) {
                score = score.max(100);
            }
        }
    }
    if lower == "kernelpatch.ko" || lower == "kernelpatch-lkm.ko" {
        score = score.max(60);
    }
    // Newer 6.18 kernels distinguish KMI generations (kg5/kg6).
    if lower.contains("-kg")
        && let Some(generation) = parse_gki_generation(&kernel_release())
        && !lower.contains(&format!("-kg{generation}"))
    {
        score = score.saturating_sub(4);
    }
    Some(score)
}

fn kpatch_search_dirs() -> Vec<std::path::PathBuf> {
    let mut dirs = Vec::new();
    for base in [KPATCH_SUBDIR, KPATCH_DIR, KPATCH_LEGACY_DIR, KPATCH_DATA_ROOT] {
        let dir = std::path::PathBuf::from(base);
        if dir.is_dir() && !dirs.contains(&dir) {
            dirs.push(dir.clone());
        }
        let kernel = dir.join(MODULE_KO_DIR);
        if kernel.is_dir() && !dirs.contains(&kernel) {
            dirs.push(kernel);
        }
    }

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
        if dir.is_dir() && !dir.join(DISABLE_FILE).exists() {
            dirs.push(dir);
        }
    }
    dirs
}

enum KpatchCandidate {
    File {
        score: u32,
        path: std::path::PathBuf,
    },
    Embedded {
        score: u32,
        name: &'static str,
        bytes: &'static [u8],
    },
}

impl KpatchCandidate {
    fn score(&self) -> u32 {
        match self {
            KpatchCandidate::File { score, .. } | KpatchCandidate::Embedded { score, .. } => *score,
        }
    }

    fn order(&self) -> u8 {
        match self {
            KpatchCandidate::File { .. } => 0,
            KpatchCandidate::Embedded { .. } => 1,
        }
    }
}

fn kpatch_candidates() -> Vec<KpatchCandidate> {
    let release = kernel_release();
    let mm = parse_kernel_mm(&release);
    let kmi = detect_kmi();
    let android = android_version_label();
    let mut candidates = Vec::new();
    let mut names = std::collections::BTreeSet::new();
    for dir in kpatch_search_dirs() {
        let rd = match fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(_) => continue,
        };
        for entry in rd.flatten() {
            if !entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
                continue;
            }
            let file_name = entry.file_name();
            let name = match file_name.to_str() {
                Some(name) => name,
                None => continue,
            };
            let Some(score) = kpatch_name_score(name, &kmi, &mm, &android) else {
                continue;
            };
            if !names.insert(name.to_string()) {
                continue;
            }
            // Only consider modules built for the same kernel major.minor as
            // the running kernel; force-loading a different KMI (e.g. a 6.12
            // module on 6.6) can never succeed and would only mask the real
            // error of the matching candidate.
            if let Ok(bytes) = fs::read(entry.path())
                && !module_mm_matches_running(&bytes, &mm)
            {
                continue;
            }
            candidates.push(KpatchCandidate::File {
                score,
                path: entry.path(),
            });
        }
    }
    for &(name, bytes) in EMBEDDED_KPATCH_KOS {
        if names.contains(name) {
            continue;
        }
        let Some(score) = kpatch_name_score(name, &kmi, &mm, &android) else {
            continue;
        };
        if !module_mm_matches_running(bytes, &mm) {
            continue;
        }
        candidates.push(KpatchCandidate::Embedded { score, name, bytes });
    }
    candidates.sort_by(|a, b| {
        b.score()
            .cmp(&a.score())
            .then_with(|| a.order().cmp(&b.order()))
    });
    candidates
}

fn try_load_kpatch_candidates(
    mut on_try: impl FnMut(&Path),
    mut on_fail: impl FnMut(&Path, &str),
) -> Result<std::path::PathBuf, String> {
    let candidates = kpatch_candidates();
    if candidates.is_empty() {
        return Err(format!("no KernelPatch LKM candidate found; {KPATCH_KO_HINT}"));
    }
    let mut errors: Vec<String> = Vec::new();
    for candidate in candidates {
        let label = match &candidate {
            KpatchCandidate::File { path, .. } => path.display().to_string(),
            KpatchCandidate::Embedded { name, .. } => format!("built-in {name}"),
        };
        on_try(Path::new(&label));
        let result = match &candidate {
            KpatchCandidate::File { path, .. } => try_load(path, ""),
            KpatchCandidate::Embedded { name, bytes, .. } => {
                // Load embedded images straight from memory (memfd), no file
                // has to be written to /data first.
                try_load_bytes(&format!("built-in {name}"), bytes, "")
            }
        };
        match result {
            Ok(LoadOutcome::Loaded) | Ok(LoadOutcome::AlreadyLoaded) => {
                mark_kpatch_lkm_active();
                if kpatch_lkm_ready() {
                    return Ok(std::path::PathBuf::from(label));
                }
                let _ = fs::remove_file(KPATCH_LKM_MARKER);
                return Err(format!(
                    "{label} was loaded but supercall 45 is not responding"
                ));
            }
            Err(e) => {
                on_fail(Path::new(&label), &e);
                errors.push(format!("{label}: {e}"));
            }
        }
    }
    if errors.is_empty() {
        Err(format!("no usable KernelPatch LKM candidate; {KPATCH_KO_HINT}"))
    } else {
        Err(format!(
            "failed to load KernelPatch LKM ({})",
            errors.join(" | ")
        ))
    }
}

fn kpatch_info_line() -> String {
    let release = kernel_release();
    let kmi = detect_kmi().unwrap_or_else(|| "unknown".to_string());
    format!("kernel: {} (kmi: {})", release, kmi)
}

/// Load KernelPatch LKM during post-fs-data before any other kernel module.
fn load_kpatch_lkm(enabled: bool) {
    // Modules never survive a reboot, so drop the previous boot's marker.
    clear_kpatch_lkm_marker();
    clear_kpatch_lkm_error();
    if !enabled {
        info!("kpatch: disabled by setting, skipping KernelPatch LKM");
        return;
    }
    if !cfg!(target_arch = "aarch64") {
        return;
    }
    if kpatch_lkm_ready() {
        info!("kpatch: KernelPatch LKM already active");
        return;
    }
    match try_load_kpatch_candidates(
        |path| info!("kpatch: trying KernelPatch LKM {}", path.display()),
        |path, err| warn!("kpatch: failed to load {}: {err}", path.display()),
    ) {
        Ok(path) => {
            let ver = kpatch_lkm_version().unwrap_or_else(|| "unknown".to_string());
            info!(
                "kpatch: KernelPatch LKM active from {} (version {ver})",
                path.display()
            );
        }
        Err(e) => {
            record_kpatch_lkm_error(&e);
            error!("kpatch: {e}");
        }
    }
}

/// Status lines used by `magisk --kp-lkm status` and future UI switches.
pub fn kpatch_lkm_status_lines() -> Vec<String> {
    let mut lines = Vec::new();
    if kpatch_lkm_ready() {
        let ver = kpatch_lkm_version().unwrap_or_else(|| "unknown".to_string());
        lines.push(format!("module: loaded (version {ver})"));
        if let Some(count) = kpatch_lkm_kpm_count() {
            lines.push(format!("kpm: {count}"));
        }
    } else {
        lines.push("module: not loaded".to_string());
        if let Some(err) = kpatch_lkm_last_error() {
            lines.push(format!("error: {err}"));
        }
    }
    lines.push(kpatch_info_line());
    let candidate = kpatch_candidates().into_iter().next().map(|c| match c {
        KpatchCandidate::File { path, .. } => path.display().to_string(),
        KpatchCandidate::Embedded { name, .. } => format!("built-in {name}"),
    });
    match candidate {
        Some(p) => lines.push(format!("candidate: {p}")),
        None => lines.push(format!("candidate: none ({KPATCH_KO_HINT})")),
    }
    lines.push(
        "loader: memfd force-load (same kernel major.minor, kallsyms symbol binding)".to_string(),
    );
    lines
}

/// Manually load the best matching KernelPatch LKM (`magisk --kp-lkm load`).
pub fn load_kpatch_lkm_manual() -> i32 {
    if !cfg!(target_arch = "aarch64") {
        eprintln!("kpatch: only arm64 is supported");
        return 1;
    }
    if kpatch_lkm_ready() {
        let ver = kpatch_lkm_version().unwrap_or_else(|| "unknown".to_string());
        println!("kpatch: already loaded (version {ver})");
        return 0;
    }
    match try_load_kpatch_candidates(
        |path| println!("kpatch: trying {}", path.display()),
        |path, err| eprintln!("kpatch: failed to load {}: {err}", path.display()),
    ) {
        Ok(path) => {
            clear_kpatch_lkm_error();
            println!("kpatch: loaded {}", path.display());
            if let Some(ver) = kpatch_lkm_version() {
                println!("kpatch: active (version {ver})");
            }
            0
        }
        Err(e) => {
            record_kpatch_lkm_error(&e);
            eprintln!("kpatch: {e}");
            1
        }
    }
}

/// Load kernel modules shipped in Magisk-internal directories and in the
/// `kernel/` directory of enabled modules.
pub fn load_kernel_modules(kpatch_enabled: bool) {
    // KernelPatch first: KPM modules and module scripts may depend on it.
    load_kpatch_lkm(kpatch_enabled);

    // Auto-load extra .ko files placed in Magisk-managed locations
    // (kernelpatch*.ko entries are skipped here and handled above).
    for (dir, label) in [
        ("/data/adb/magisk/kp-next/kernel", "magisk/kp-next/kernel"),
        ("/data/adb/magisk/kp-next", "magisk/kp-next"),
        ("/data/adb/magisk/kernel", "magisk/kernel"),
        ("/data/adb/magisk", "magisk"),
    ] {
        let path = Path::new(dir);
        if path.is_dir() {
            load_dir(path, label);
        }
    }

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

enum LoadTarget {
    /// A regular file somewhere on the filesystem.
    File(std::path::PathBuf),
    /// A KernelPatch LKM variant embedded in the magisk binary; loaded
    /// directly from memory (memfd + finit_module), nothing is written to
    /// /data first.
    Embedded(&'static str, &'static [u8]),
}

/// Pick the built-in KernelPatch LKM variant that best matches the running
/// kernel: prefer one whose vermagic matches the running kernel major.minor,
/// and prefer the variant whose KMI name appears in the user's request.
fn embedded_for_running_kernel(request: &str) -> Option<LoadTarget> {
    let current_mm = parse_kernel_mm(&kernel_release());
    let lower = request.to_ascii_lowercase();
    let mut best: Option<(&'static str, &'static [u8], i32)> = None;
    for (name, bytes) in EMBEDDED_KPATCH_KOS {
        let mm = module_vermagic(bytes).as_deref().and_then(parse_kernel_mm);
        let mut score = match (mm, current_mm) {
            (Some(a), Some(b)) if a == b => 1,
            _ => continue,
        };
        let kmi = name.split('_').next().unwrap_or("").to_ascii_lowercase();
        if !kmi.is_empty() && lower.contains(&kmi) {
            score += 1;
        }
        if best.map_or(true, |(_, _, s)| score > s) {
            best = Some((name, bytes, score));
        }
    }
    best.map(|(n, b, _)| LoadTarget::Embedded(n, b))
}

/// Resolve an argument for `magisk load`. Accepts an existing file, a bare
/// file name found in the known KernelPatch search directories, or — even if
/// the file was never there — one of the LKM variants embedded in Magisk.
fn resolve_load_target(path: &str) -> Option<LoadTarget> {
    let requested = Path::new(path);
    if requested.is_file() {
        return Some(LoadTarget::File(requested.to_path_buf()));
    }
    let base = requested.file_name()?.to_str()?;
    if let Some((name, bytes)) = EMBEDDED_KPATCH_KOS.iter().find(|(n, _)| *n == base) {
        return Some(LoadTarget::Embedded(name, bytes));
    }
    for dir in kpatch_search_dirs() {
        let candidate = dir.join(base);
        if candidate.is_file() {
            return Some(LoadTarget::File(candidate));
        }
    }
    if is_kpatch_ko(base) {
        return embedded_for_running_kernel(path);
    }
    None
}

/// Manually load a single kernel module, used by `magisk load FILE`.
pub fn load_ko_manual(path: &str, params: &str) -> i32 {
    let Some(target) = resolve_load_target(path) else {
        eprintln!("{path}: No such file or directory (os error 2)");
        let base = Path::new(path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(path);
        if is_kpatch_ko(base) {
            let hint = EMBEDDED_KPATCH_KOS
                .iter()
                .map(|(name, _)| *name)
                .collect::<Vec<_>>()
                .join(", ");
            eprintln!(
                "kpatch: {} (built-ins: {hint})",
                kpatch_info_line()
            );
            eprintln!(
                "kpatch: no matching file, and no built-in matches the running kernel major.minor"
            );
            eprintln!("kpatch: run `magisk --kp-lkm load` to load the best match automatically");
        }
        return 1;
    };
    let display = match &target {
        LoadTarget::File(p) => p.display().to_string(),
        LoadTarget::Embedded(name, _) => format!("built-in {name}"),
    };
    let is_kpatch = is_kpatch_ko(&display);
    let result = match &target {
        LoadTarget::File(p) => try_load(p, params),
        LoadTarget::Embedded(name, bytes) => {
            println!("kpatch: loading built-in {name} from memory");
            try_load_bytes(&display, bytes, params)
        }
    };
    match result {
        Ok(outcome @ (LoadOutcome::Loaded | LoadOutcome::AlreadyLoaded)) => {
            if is_kpatch {
                mark_kpatch_lkm_active();
                if !kpatch_lkm_ready() {
                    let _ = fs::remove_file(KPATCH_LKM_MARKER);
                    let msg = format!(
                        "{} was loaded but supercall 45 is not responding",
                        display
                    );
                    record_kpatch_lkm_error(&msg);
                    eprintln!("{msg}");
                    return 1;
                }
            }
            match outcome {
                LoadOutcome::Loaded => {
                    println!("{display}: loaded");
                }
                _ => {
                    println!("{display}: already loaded");
                }
            }
            0
        }
        Err(e) => {
            if is_kpatch {
                record_kpatch_lkm_error(&format!("{display}: {e}"));
            }
            eprintln!("{display}: {e}");
            1
        }
    }
}

const AVC_SPOOF_PARAM: &str = "/sys/module/avc_spoof/parameters/enabled";
const AVC_SPOOF_KO: &str = "avc_spoof.ko";
const AVC_SPOOF_KPM_NAME: &str = "avc-spoof";
const AVC_SPOOF_KPM_PATH: &str = "/data/adb/magisk/kp-next/avc_spoof.kpm";
const AVC_SPOOF_KPM_BYTES: &[u8] = include_bytes!("../../../tools/avc_spoof/avc_spoof.kpm");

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

fn kpatch_kpm_info(name: &str) -> Option<String> {
    if !kpatch_lkm_ready() {
        return None;
    }
    let cname = CString::new(name).ok()?;
    let mut buf = [0u8; 1024];
    let ret = unsafe {
        libc::syscall(
            SUPER_SYSCALL_NR,
            std::ptr::null::<u8>(),
            SUPERCALL_KPM_INFO,
            cname.as_ptr(),
            buf.as_mut_ptr(),
            buf.len(),
        )
    };
    if ret <= 0 {
        return None;
    }
    Some(String::from_utf8_lossy(&buf).trim_end_matches('\0').to_string())
}

fn avc_spoof_kpm_loaded() -> bool {
    kpatch_kpm_info(AVC_SPOOF_KPM_NAME).is_some()
}

fn kpatch_kpm_control(name: &str, args: &str) -> Result<String, String> {
    if !kpatch_lkm_ready() {
        return Err("KernelPatch LKM is not loaded".to_string());
    }
    let cname = CString::new(name).map_err(|_| "invalid KPM name".to_string())?;
    let cargs = CString::new(args).map_err(|_| "invalid KPM args".to_string())?;
    let mut out = [0u8; 256];
    let ret = unsafe {
        libc::syscall(
            SUPER_SYSCALL_NR,
            std::ptr::null::<u8>(),
            SUPERCALL_KPM_CONTROL,
            cname.as_ptr(),
            cargs.as_ptr(),
            out.as_mut_ptr(),
            out.len(),
        )
    };
    if ret < 0 {
        return Err(format!("KPM control failed: {}", -ret));
    }
    Ok(String::from_utf8_lossy(&out)
        .trim_end_matches('\0')
        .to_string())
}

fn ensure_avc_spoof_kpm_file() -> Result<(), String> {
    // Drop the legacy obvious file left by older builds.
    let _ = fs::remove_file("/data/adb/magisk/avc_spoof.kpm");
    let path = Path::new(AVC_SPOOF_KPM_PATH);
    let up_to_date = fs::metadata(path)
        .map(|m| m.len() == AVC_SPOOF_KPM_BYTES.len() as u64)
        .unwrap_or(false);
    if !up_to_date {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).ok();
        }
        fs::write(path, AVC_SPOOF_KPM_BYTES)
            .map_err(|e| format!("failed to write {AVC_SPOOF_KPM_PATH}: {e}"))?;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o644));
    }
    Ok(())
}

fn control_avc_spoof_kpm(enable: bool) -> Result<(), String> {
    if !kpatch_lkm_ready() {
        return Err("KernelPatch LKM is not loaded".to_string());
    }
    ensure_avc_spoof_kpm_file()?;
    if !avc_spoof_kpm_loaded() {
        let cpath = CString::new(AVC_SPOOF_KPM_PATH).map_err(|_| "invalid path".to_string())?;
        let ret = unsafe {
            libc::syscall(
                SUPER_SYSCALL_NR,
                std::ptr::null::<u8>(),
                SUPERCALL_KPM_LOAD,
                cpath.as_ptr(),
                std::ptr::null::<u8>(),
                std::ptr::null::<u8>(),
            )
        };
        if ret < 0 && !avc_spoof_kpm_loaded() {
            return Err(format!("failed to load {AVC_SPOOF_KPM_PATH}: {}", -ret));
        }
    }
    let arg = if enable { "1" } else { "0" };
    kpatch_kpm_control(AVC_SPOOF_KPM_NAME, arg)?;
    Ok(())
}

fn avc_spoof_kpm_status() -> Option<bool> {
    if !avc_spoof_kpm_loaded() {
        return None;
    }
    let out = kpatch_kpm_control(AVC_SPOOF_KPM_NAME, "").ok()?;
    if out.starts_with("disabled") {
        Some(false)
    } else if out.starts_with("enabled") {
        Some(true)
    } else {
        None
    }
}

/// Query whether the AVC spoof is loaded and enabled.
/// Supports both the standalone `avc_spoof.ko` module and the
/// KernelPatch-Next KPM backend. Returns `None` when neither is loaded.
pub fn avc_spoof_status() -> Option<bool> {
    if let Ok(content) = fs::read_to_string(AVC_SPOOF_PARAM) {
        return parse_avc_spoof_param(&content);
    }
    avc_spoof_kpm_status()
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

/// Enable or disable AVC log spoofing. When enabling and no backend is loaded
/// yet, tries `avc_spoof.ko` from an enabled module first, then falls back to
/// the bundled KPM loaded through KernelPatch-Next.
pub fn set_avc_spoof(enable: bool) -> Result<(), String> {
    if avc_spoof_param_loaded() {
        return write_avc_spoof_param(enable);
    }
    if avc_spoof_kpm_loaded() {
        return control_avc_spoof_kpm(enable);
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
    if kpatch_lkm_ready() {
        control_avc_spoof_kpm(true)?;
        info!("avc_spoof: enabled through KernelPatch-Next KPM");
        return Ok(());
    }
    Err(format!(
        "{AVC_SPOOF_KO} is not loaded and no enabled module provides it; alternatively load KernelPatch-Next so the bundled avc_spoof.kpm can be used"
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
    if avc_spoof_kpm_loaded() || (enable && kpatch_lkm_ready()) {
        match control_avc_spoof_kpm(enable) {
            Ok(()) => info!(
                "avc_spoof: {} (kpatch kpm)",
                if enable { "enabled" } else { "disabled" }
            ),
            Err(e) => error!("avc_spoof: {e}"),
        }
        return;
    }
    if enable {
        warn!(
            "avc_spoof: enabled in settings but neither {AVC_SPOOF_KO} nor KernelPatch-Next is available"
        );
    }
}

/// Entry point for the `load` applet (`magisk load FILE [PARAMS...]`).
pub fn load_ko_applet_main(argc: i32, argv: *mut *mut libc::c_char) -> i32 {
    if argc < 2 || argv.is_null() {
        eprintln!("Usage: load FILE [PARAMS...]");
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
    let Some(path) = read_arg(1) else {
        eprintln!("Usage: load FILE [PARAMS...]");
        return 1;
    };
    let mut params = Vec::new();
    for i in 2..argc {
        if let Some(arg) = read_arg(i) {
            params.push(arg);
        }
    }
    load_ko_manual(&path, &params.join(" "))
}
