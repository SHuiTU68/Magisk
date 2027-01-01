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
   --avc-spoof on|off|status toggle built-in AVC log spoofing
   --kp-lkm ARGS             manage the KernelPatch (KPatch-Next) LKM backend
                             (status|load [FILE]|on|off)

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
    KpatchLkm(KpatchLkm),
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
    #[argh(positional, greedy)]
    args: Vec<String>,
}

#[derive(FromArgs)]
#[argh(subcommand, name = "load")]
struct LoadCmd {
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
#[argh(subcommand, name = "--kp-lkm")]
struct KpatchLkm {
    #[argh(positional)]
    action: String,
    #[argh(positional, greedy)]
    args: Vec<String>,
}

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
            LoadKo(self::LoadKo { args }) | LoadCmd(self::LoadCmd { args }) => {
                if args.is_empty() {
                    eprintln!("Usage: magisk load FILE.ko [PARAMS...]");
                    return Ok(1);
                }
                let params = args[1..].join(" ");
                return Ok(crate::kmod::load_ko_manual(&args[0], &params));
            }
            AvcSpoof(self::AvcSpoof { action }) => {
                return Ok(avc_spoof_cli(&action));
            }
            KpatchLkm(self::KpatchLkm { action, args }) => {
                return Ok(kpatch_lkm_cli(&action, &args));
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
            // (avc_spoof.ko or KernelPatch-Next KPM) is loaded.
            let sql = format!(
                "INSERT OR REPLACE INTO settings (key,value) VALUES('avc_spoof',{})",
                enable as i32
            );
            if db_exec_sql(&sql).is_err() {
                // Same as --kp-lkm: persisting must not fail the toggle.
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

fn kpatch_lkm_cli(action: &str, args: &[String]) -> i32 {
    match action {
        "status" => {
            for line in crate::kmod::kpatch_lkm_status_lines() {
                println!("{line}");
            }
            let saved = db_exec_sql("SELECT value FROM settings WHERE key='kpatch_lkm'")
                .ok()
                .and_then(|lines| lines.into_iter().next())
                .and_then(|line| line.split_once('=').map(|(_, v)| v.trim().to_string()));
            match saved.as_deref() {
                Some("0") => println!("boot setting: disabled"),
                Some("1") => println!("boot setting: enabled"),
                _ => println!("boot setting: enabled (default)"),
            }
            0
        }
        "load" => match args.first() {
            Some(path) => crate::kmod::load_ko_manual(path, ""),
            None => crate::kmod::load_kpatch_lkm_manual(),
        },
        "on" | "off" => {
            let enable = action == "on";
            let sql = format!(
                "INSERT OR REPLACE INTO settings (key,value) VALUES('kpatch_lkm',{})",
                enable as i32
            );
            if db_exec_sql(&sql).is_err() {
                // The toggle in the app must not bounce back when the daemon
                // cannot be reached; warn and keep going so the switch state
                // and the immediate load attempt still happen.
                eprintln!("kpatch: failed to save setting to magisk.db");
            }
            if enable {
                let rc = crate::kmod::load_kpatch_lkm_manual();
                if rc != 0 {
                    eprintln!("kpatch: enabled for next boot (current load failed)");
                }
            } else {
                println!("kpatch: disabled for next boot (already loaded module stays until reboot)");
            }
            0
        }
        _ => {
            eprintln!("Usage: magisk --kp-lkm status|load [FILE]|on|off");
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
