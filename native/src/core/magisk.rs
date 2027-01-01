use crate::consts::{APPLET_NAMES, POST_FS_DATA_WAIT_TIME};
use crate::daemon::connect_daemon;
use crate::ffi::{RequestCode, denylist_cli, get_magisk_tmp, install_module, unlock_blocks};
use crate::flags::{MAGISK_VER_CODE, MAGISK_VERSION};
use crate::mount::find_preinit_device;
use crate::selinux::restorecon;
use crate::socket::{Decodable, Encodable};
use argh::FromArgs;
use base::{CmdArgs, EarlyExitExt, LoggedResult, Utf8CString, argh, clone_attr};
use nix::poll::{PollFd, PollFlags, PollTimeout};
use std::ffi::c_char;
use std::os::fd::AsFd;
use std::process::exit;

fn print_usage() {
    eprintln!(
        r#"Magisk - Multi-purpose Utility

Usage: magisk [applet [arguments]...]
   or: magisk [options]...

Options:
   -c                        print current binary version
   -v                        print running daemon version
   -V                        print running daemon version code
   --list                    list all available applets
   --remove-modules [-n]     remove all modules, reboot if -n is not provided
   --install-module ZIP      install a module zip file
   load FILE.ko [PARAMS]     load a kernel module (.ko) into the kernel
   load --list               list loaded and available kernel modules
   load --unload MODULE      unload a loaded kernel module
   --avc-spoof on|off|status toggle AVC log spoofing (avc_spoof.ko)
   --hide-path ls|add PATH|rm PATH|clear|diag hide mount paths and clean /proc/self/mountinfo leaks
                             manage mount paths hidden from app namespaces
   --su-hidden on|off|status secure su mode: hide fixed su path, keep su working for granted apps
   --overlay-status             show OverlayFS staging backend (tmpfs preferred, ext4 fallback)

Advanced Options (Internal APIs):
   --daemon                  manually start magisk daemon
   --stop                    remove all magisk changes and stop daemon
   --[init trigger]          callback on init triggers. Valid triggers:
                             post-fs-data, service, boot-complete, zygote-restart
   --unlock-blocks           set BLKROSET flag to OFF for all block devices
   --restorecon              restore selinux context on Magisk files
   --clone-attr SRC DEST     clone permission, owner, and selinux context
   --clone SRC DEST          clone SRC to DEST
   --sqlite SQL              exec SQL commands to Magisk database
   --path                    print Magisk tmpfs mount path
   --denylist ARGS           denylist config CLI
   --preinit-device          resolve a device to store preinit files

Available applets:
     {}
"#,
        APPLET_NAMES.join(", ")
    );
}

#[derive(FromArgs)]
struct Cli {
    #[argh(subcommand)]
    action: MagiskAction,
}

#[derive(FromArgs)]
#[argh(subcommand)]
enum MagiskAction {
    LocalVersion(LocalVersion),
    Version(Version),
    VersionCode(VersionCode),
    List(ListApplets),
    RemoveModules(RemoveModules),
    InstallModule(InstallModule),
    Daemon(StartDaemon),
    Stop(StopDaemon),
    PostFsData(PostFsData),
    Service(ServiceCmd),
    BootComplete(BootComplete),
    ZygoteRestart(ZygoteRestart),
    UnlockBlocks(UnlockBlocks),
    RestoreCon(RestoreCon),
    CloneAttr(CloneAttr),
    CloneFile(CloneFile),
    Sqlite(Sqlite),
    Path(PathCmd),
    DenyList(DenyList),
    LoadKo(LoadKo),
    LoadCmd(LoadCmd),
    AvcSpoof(AvcSpoof),
    HidePath(HidePath),
    SuHidden(SuHidden),
    OverlayStatus(OverlayStatus),
    PreInitDevice(PreInitDevice),
}

#[derive(FromArgs)]
#[argh(subcommand, name = "-c")]
struct LocalVersion {}

#[derive(FromArgs)]
#[argh(subcommand, name = "-v")]
struct Version {}

#[derive(FromArgs)]
#[argh(subcommand, name = "-V")]
struct VersionCode {}

#[derive(FromArgs)]
#[argh(subcommand, name = "--list")]
struct ListApplets {}

#[derive(FromArgs)]
#[argh(subcommand, name = "--remove-modules")]
struct RemoveModules {
    #[argh(switch, short = 'n')]
    no_reboot: bool,
}

#[derive(FromArgs)]
#[argh(subcommand, name = "--install-module")]
struct InstallModule {
    #[argh(positional)]
    zip: Utf8CString,
}

#[derive(FromArgs)]
#[argh(subcommand, name = "--daemon")]
struct StartDaemon {}

#[derive(FromArgs)]
#[argh(subcommand, name = "--stop")]
struct StopDaemon {}

#[derive(FromArgs)]
#[argh(subcommand, name = "--post-fs-data")]
struct PostFsData {}

#[derive(FromArgs)]
#[argh(subcommand, name = "--service")]
struct ServiceCmd {}

#[derive(FromArgs)]
#[argh(subcommand, name = "--boot-complete")]
struct BootComplete {}

#[derive(FromArgs)]
#[argh(subcommand, name = "--zygote-restart")]
struct ZygoteRestart {}

#[derive(FromArgs)]
#[argh(subcommand, name = "--unlock-blocks")]
struct UnlockBlocks {}

#[derive(FromArgs)]
#[argh(subcommand, name = "--restorecon")]
struct RestoreCon {}

#[derive(FromArgs)]
#[argh(subcommand, name = "--clone-attr")]
struct CloneAttr {
    #[argh(positional)]
    from: Utf8CString,
    #[argh(positional)]
    to: Utf8CString,
}

#[derive(FromArgs)]
#[argh(subcommand, name = "--clone")]
struct CloneFile {
    #[argh(positional)]
    from: Utf8CString,
    #[argh(positional)]
    to: Utf8CString,
}

#[derive(FromArgs)]
#[argh(subcommand, name = "--sqlite")]
struct Sqlite {
    #[argh(positional)]
    sql: String,
}

#[derive(FromArgs)]
#[argh(subcommand, name = "--path")]
struct PathCmd {}

#[derive(FromArgs)]
#[argh(subcommand, name = "--denylist")]
struct DenyList {
    #[argh(positional, greedy)]
    args: Vec<String>,
}

#[derive(FromArgs)]
#[argh(subcommand, name = "--load-ko")]
struct LoadKo {
    #[argh(switch, short = 'l', description = "list loaded and available kernel modules")]
    list: bool,
    #[argh(option, long = "unload", description = "unload a loaded kernel module")]
    unload: Option<String>,
    #[argh(positional, greedy)]
    args: Vec<String>,
}

#[derive(FromArgs)]
#[argh(subcommand, name = "load")]
struct LoadCmd {
    #[argh(switch, short = 'l', description = "list loaded and available kernel modules")]
    list: bool,
    #[argh(option, long = "unload", description = "unload a loaded kernel module")]
    unload: Option<String>,
    #[argh(positional, greedy)]
    args: Vec<String>,
}

#[derive(FromArgs)]
#[argh(subcommand, name = "--avc-spoof")]
struct AvcSpoof {
    #[argh(positional)]
    action: String,
}

#[derive(FromArgs)]
#[argh(subcommand, name = "--hide-path")]
struct HidePath {
    #[argh(positional)]
    action: String,
    #[argh(positional)]
    path: Option<String>,
}

#[derive(FromArgs)]
#[argh(subcommand, name = "--su-hidden")]
struct SuHidden {
    #[argh(positional)]
    action: String,
}

#[derive(FromArgs)]
#[argh(subcommand, name = "--overlay-status")]
struct OverlayStatus {}

#[derive(FromArgs)]
#[argh(subcommand, name = "--preinit-device")]
struct PreInitDevice {}

impl MagiskAction {
    fn exec(self) -> LoggedResult<i32> {
        use MagiskAction::*;
        match self {
            LocalVersion(_) => {
                #[cfg(debug_assertions)]
                println!("{MAGISK_VERSION}:MAGISK:D ({MAGISK_VER_CODE})");
                #[cfg(not(debug_assertions))]
                println!("{MAGISK_VERSION}:MAGISK:R ({MAGISK_VER_CODE})");
            }
            Version(_) => {
                let mut fd = connect_daemon(RequestCode::CHECK_VERSION, false)?;
                let ver = String::decode(&mut fd)?;
                println!("{ver}");
            }
            VersionCode(_) => {
                let mut fd = connect_daemon(RequestCode::CHECK_VERSION_CODE, false)?;
                let ver = i32::decode(&mut fd)?;
                println!("{ver}");
            }
            List(_) => {
                for name in APPLET_NAMES {
                    println!("{name}");
                }
            }
            RemoveModules(self::RemoveModules { no_reboot }) => {
                let mut fd = connect_daemon(RequestCode::REMOVE_MODULES, false)?;
                let do_reboot = !no_reboot;
                do_reboot.encode(&mut fd)?;
                return Ok(i32::decode(&mut fd)?);
            }
            InstallModule(self::InstallModule { zip }) => {
                install_module(&zip);
            }
            Daemon(_) => {
                let _ = connect_daemon(RequestCode::START_DAEMON, true)?;
            }
            Stop(_) => {
                let mut fd = connect_daemon(RequestCode::STOP_DAEMON, false)?;
                return Ok(i32::decode(&mut fd)?);
            }
            PostFsData(_) => {
                let fd = connect_daemon(RequestCode::POST_FS_DATA, true)?;
                let mut pfd = [PollFd::new(fd.as_fd(), PollFlags::POLLIN)];
                nix::poll::poll(
                    &mut pfd,
                    PollTimeout::try_from(POST_FS_DATA_WAIT_TIME * 1000)?,
                )?;
            }
            Service(_) => {
                let _ = connect_daemon(RequestCode::LATE_START, true)?;
            }
            BootComplete(_) => {
                let _ = connect_daemon(RequestCode::BOOT_COMPLETE, false)?;
            }
            ZygoteRestart(_) => {
                let _ = connect_daemon(RequestCode::ZYGOTE_RESTART, false)?;
            }
            UnlockBlocks(_) => {
                unlock_blocks();
            }
            RestoreCon(_) => {
                restorecon();
            }
            CloneAttr(self::CloneAttr { from, to }) => {
                clone_attr(&from, &to)?;
            }
            CloneFile(self::CloneFile { from, to }) => {
                from.copy_to(&to)?;
            }
            Sqlite(self::Sqlite { sql }) => {
                let mut fd = connect_daemon(RequestCode::SQLITE_CMD, false)?;
                sql.encode(&mut fd)?;
                loop {
                    let line = String::decode(&mut fd)?;
                    if line.is_empty() {
                        return Ok(0);
                    }
                    println!("{line}");
                }
            }
            Path(_) => {
                let tmp = get_magisk_tmp();
                if tmp.is_empty() {
                    return Ok(1);
                } else {
                    println!("{tmp}");
                }
            }
            DenyList(self::DenyList { mut args }) => {
                return Ok(denylist_cli(&mut args));
            }
            LoadKo(self::LoadKo { list, unload, args })
            | LoadCmd(self::LoadCmd { list, unload, args }) => {
                if list {
                    return Ok(crate::kmod::list_ko_cli());
                }
                if let Some(name) = unload {
                    return Ok(crate::kmod::unload_ko_manual(&name));
                }
                if args.is_empty() {
                    eprintln!(
                        "Usage: magisk load FILE.ko [PARAMS...] | --list | --unload MODULE"
                    );
                    return Ok(1);
                }
                let params = args[1..].join(" ");
                return Ok(crate::kmod::load_ko_manual(&args[0], &params));
            }
            AvcSpoof(self::AvcSpoof { action }) => {
                return Ok(avc_spoof_cli(&action));
            }
            HidePath(self::HidePath { action, path }) => {
                return Ok(hide_path_cli(&action, path.as_deref()));
            }
            SuHidden(self::SuHidden { action }) => {
                return Ok(su_hidden_cli(&action));
            }
            OverlayStatus(_) => {
                let status = crate::module::overlay_backend_status();
                let mut lines = status.lines();
                let backend = lines.next().unwrap_or("uninitialized");
                let trim = lines.next().unwrap_or("periodic-fstrim");
                println!("overlay-backend: {backend}");
                println!("trim: {trim}");
                match backend {
                    "tmpfs" => println!(
                        "overlay: RAM staging; metacopy=on/index=on/xino=on/sparse=on when supported, compacted lowerdirs, zero flash writes"
                    ),
                    "ext4" => println!(
                        "overlay: read-only lowerdir-only on disk; noatime/nodiratime, compacted lowerdirs, no upperdir, runtime injections on tmpfs"
                    ),
                    _ => println!("overlay: not initialized or Magic Mount fallback"),
                }
                return Ok(0);
            }
            PreInitDevice(_) => {
                let name = find_preinit_device();
                if name.is_empty() {
                    return Ok(1);
                } else {
                    println!("{name}");
                }
            }
        };
        Ok(0)
    }
}

fn db_exec_sql(sql: &str) -> LoggedResult<Vec<String>> {
    let mut fd = connect_daemon(RequestCode::SQLITE_CMD, false)?;
    sql.encode(&mut fd)?;
    let mut lines = Vec::new();
    loop {
        let line = String::decode(&mut fd)?;
        if line.is_empty() {
            break;
        }
        lines.push(line);
    }
    Ok(lines)
}

fn avc_spoof_cli(action: &str) -> i32 {
    match action {
        "on" | "off" => {
            let enable = action == "on";
            // Persist the boot setting first so the switch in the app can always
            // be toggled. The runtime backend is applied immediately when
            // available; otherwise the setting takes effect once a backend
            // (avc_spoof.ko) is loaded.
            let sql = format!(
                "INSERT OR REPLACE INTO settings (key,value) VALUES('avc_spoof',{})",
                enable as i32
            );
            if db_exec_sql(&sql).is_err() {
                // Persisting must not fail the toggle.
                eprintln!("avc-spoof: failed to save setting to magisk.db");
            }
            match crate::kmod::set_avc_spoof(enable) {
                Ok(()) => {
                    println!("avc-spoof: {}", if enable { "enabled" } else { "disabled" });
                }
                Err(e) if enable => {
                    println!("avc-spoof: enabled for next boot ({e})");
                }
                Err(e) => {
                    println!("avc-spoof: disabled for next boot ({e})");
                }
            }
            0
        }
        "status" => {
            match crate::kmod::avc_spoof_status() {
                Some(true) => println!("module: loaded, enabled"),
                Some(false) => println!("module: loaded, disabled"),
                None => println!("module: not loaded"),
            }
            let saved = db_exec_sql("SELECT value FROM settings WHERE key='avc_spoof'")
                .ok()
                .and_then(|lines| lines.into_iter().next())
                .and_then(|line| line.split_once('=').map(|(_, v)| v.trim().to_string()));
            match saved.as_deref() {
                Some("0") => println!("boot setting: disabled"),
                _ => println!("boot setting: enabled (default)"),
            }
            0
        }
        _ => {
            eprintln!("Usage: magisk --avc-spoof on|off|status");
            1
        }
    }
}

// Normalizes a user supplied path into a canonical prefix for hide_paths:
// trims whitespace, strips a trailing slash, and requires an absolute path.
fn normalize_hide_path(path: &str) -> Option<String> {
    let path = path.trim();
    if !path.starts_with('/') {
        return None;
    }
    let trimmed = path.trim_end_matches('/');
    let trimmed = if trimmed.is_empty() { "/" } else { trimmed };
    Some(trimmed.to_string())
}

fn hide_path_cli(action: &str, path: Option<&str>) -> i32 {
    match action {
        "diag" => {
            let (daemon_removed, init_removed) = crate::module::unexpose_hidden_mounts();
            println!("hide-path: unexposed {daemon_removed} mount(s) in daemon namespace");
            println!("hide-path: unexposed {init_removed} mount(s) in init namespace");
            let remaining = crate::module::list_exposed_mounts();
            if remaining.is_empty() {
                println!("hide-path: no root-exposing mounts remain");
            } else {
                println!("hide-path: {} root-exposing mount(s) remain:", remaining.len());
                for line in remaining {
                    println!("  {line}");
                }
            }
            0
        }
        "ls" | "list" => {
            let sql = "SELECT path FROM hide_paths ORDER BY path".to_string();
            match db_exec_sql(&sql) {
                Ok(lines) => {
                    if lines.is_empty() {
                        println!("(no hidden paths)");
                    } else {
                        for line in lines {
                            // Output format is "path=path"
                            match line.split_once('=') {
                                Some((_, v)) => println!("{v}"),
                                None => println!("{line}"),
                            }
                        }
                    }
                    0
                }
                Err(_) => {
                    eprintln!("hide-path: failed to query magisk.db");
                    1
                }
            }
        }
        "add" => {
            let Some(path) = path else {
                eprintln!("Usage: magisk --hide-path add PATH");
                return 1;
            };
            let Some(path) = normalize_hide_path(path) else {
                eprintln!("hide-path: path must be absolute, e.g. /adb/modules/zygisk_lsposed");
                return 1;
            };
            let sql = format!(
                "INSERT OR REPLACE INTO hide_paths (path) VALUES('{}')",
                path.replace('\'', "''")
            );
            match db_exec_sql(&sql) {
                Ok(_) => {
                    println!("hide-path: added {path} (applies to newly forked app processes)");
                    0
                }
                Err(_) => {
                    eprintln!("hide-path: failed to add {path}");
                    1
                }
            }
        }
        "rm" | "remove" => {
            let Some(path) = path else {
                eprintln!("Usage: magisk --hide-path rm PATH");
                return 1;
            };
            let Some(path) = normalize_hide_path(path) else {
                eprintln!("hide-path: path must be absolute");
                return 1;
            };
            let sql = format!(
                "DELETE FROM hide_paths WHERE path='{}'",
                path.replace('\'', "''")
            );
            match db_exec_sql(&sql) {
                Ok(_) => {
                    println!("hide-path: removed {path}");
                    0
                }
                Err(_) => {
                    eprintln!("hide-path: failed to remove {path}");
                    1
                }
            }
        }
        "clear" => {
            match db_exec_sql("DELETE FROM hide_paths") {
                Ok(_) => {
                    println!("hide-path: cleared all hidden paths");
                    0
                }
                Err(_) => {
                    eprintln!("hide-path: failed to clear");
                    1
                }
            }
        }
        _ => {
            eprintln!("Usage: magisk --hide-path ls|add PATH|rm PATH|clear|diag");
            1
        }
    }
}

fn su_hidden_cli(action: &str) -> i32 {
    match action {
        "on" | "off" => {
            let enable = action == "on";
            let sql = format!(
                "INSERT OR REPLACE INTO settings (key,value) VALUES('su_hidden',{})",
                enable as i32
            );
            match db_exec_sql(&sql) {
                Ok(_) => {
                    if enable {
                        println!("su-hidden: secure su enabled for next boot");
                        println!("fixed su symlink (<magisk_tmp>/su) is removed; PATH su entries");
                        println!("stay compatible with all shells including Termux.");
                        println!("Granted apps can still run `su` normally; ungranted apps");
                        println!("and detectors never see the su mount.");
                    } else {
                        println!("su-hidden: secure su disabled for next boot");
                        println!("traditional ./magisk su links will be restored.");
                    }
                    0
                }
                Err(_) => {
                    eprintln!("su-hidden: failed to save setting");
                    1
                }
            }
        }
        "status" => {
            match db_exec_sql("SELECT value FROM settings WHERE key='su_hidden'") {
                Ok(lines) => {
                    // Secure su mode is on by default until explicitly disabled.
                    let disabled = lines.iter().any(|l| l.ends_with("=0"));
                    let enabled = !disabled;
                    println!("{}", if enabled { "enabled" } else { "disabled" });
                    0
                }
                Err(_) => {
                    eprintln!("su-hidden: failed to query setting");
                    1
                }
            }
        }
        _ => {
            eprintln!("Usage: magisk --su-hidden on|off|status");
            1
        }
    }
}

pub fn magisk_main(argc: i32, argv: *mut *mut c_char) -> i32 {
    if argc < 2 {
        print_usage();
        exit(1);
    }
    let mut cmds = CmdArgs::new(argc, argv.cast()).0;
    // We need to manually inject "--" so that all actions can be treated as subcommands
    cmds.insert(1, "--");
    let cli = Cli::from_args(&cmds[..1], &cmds[1..]).on_early_exit(print_usage);
    cli.action.exec().unwrap_or(1)
}
