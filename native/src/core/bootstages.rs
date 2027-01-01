use crate::consts::{APP_DATA_DIR, APP_PACKAGE_NAME, DATABIN, MODULEROOT, SECURE_DIR, intl_path};
use crate::daemon::MagiskD;
use crate::db::MultiuserMode;
use crate::ffi::{
    DbEntryKey, RequestCode, check_key_combo, exec_common_scripts, exec_module_scripts,
    get_magisk_tmp, initialize_denylist,
};
use crate::logging::setup_logfile;
use crate::module::disable_modules;
use crate::mount::{clean_mounts, setup_preinit_dir};
use crate::resetprop::get_prop;
use crate::selinux::restorecon;
use base::const_format::concatcp;
use base::{BufReadExt, FsPathBuilder, ResultExt, Utf8CStrBuf, cstr, error, info, warn};
use bitflags::bitflags;
use nix::fcntl::OFlag;
use std::io::BufReader;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::process::{Command, Stdio};
use std::sync::atomic::Ordering;

bitflags! {
    #[derive(Default)]
    pub struct BootState : u32 {
        const PostFsDataDone = 1 << 0;
        const LateStartDone = 1 << 1;
        const BootComplete = 1 << 2;
        const SafeMode = 1 << 3;
    }
}

impl MagiskD {
    fn setup_magisk_env(&self) -> bool {
        info!("* Initializing Magisk environment");

        let mut buf = cstr::buf::default();

        for user in self.get_users() {
            buf.clear();
            buf.append_path(APP_DATA_DIR)
                .append_path_fmt(user)
                .append_path(APP_PACKAGE_NAME)
                .append_path("install");
            if buf.exists() {
                break;
            }
        }

        // Alternative binaries paths
        let alt_bin_dirs = [
            cstr!("/cache/data_adb/magisk"),
            cstr!("/data/magisk"),
            &buf,
        ];
        for dir in alt_bin_dirs {
            if dir.exists() {
                cstr!(DATABIN).remove_all().ok();
                dir.copy_to(cstr!(DATABIN)).ok();
                dir.remove_all().ok();
            }
        }
        cstr!("/cache/data_adb").remove_all().ok();

        // Directories in /data/adb
        cstr!(SECURE_DIR).follow_link().chmod(0o700).log_ok();
        cstr!(DATABIN).mkdir(0o755).log_ok();
        cstr!(MODULEROOT).mkdir(0o755).log_ok();
        cstr!(concatcp!(SECURE_DIR, "/post-fs-data.d"))
            .mkdir(0o755)
            .log_ok();
        cstr!(concatcp!(SECURE_DIR, "/service.d"))
            .mkdir(0o755)
            .log_ok();
        restorecon();

        let busybox = cstr!(concatcp!(DATABIN, "/busybox"));
        if !busybox.exists() {
            return false;
        }

        let tmp_bb = buf.append_path(get_magisk_tmp()).append_path(intl_path("busybox"));
        tmp_bb.mkdirs(0o755).ok();
        tmp_bb.append_path("busybox");
        busybox.copy_to(tmp_bb).ok();
        tmp_bb.follow_link().chmod(0o755).log_ok();

        // Install busybox applets
        Command::new(&tmp_bb)
            .arg("--install")
            .arg("-s")
            .arg(tmp_bb.parent_dir().unwrap_or_default())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .log_ok();

        // magisk32 and magiskpolicy are not installed into ramdisk and has to be copied
        // from data to magisk tmp
        let magisk32 = cstr!(concatcp!(DATABIN, "/magisk32"));
        if magisk32.exists() {
            let tmp = buf.append_path(get_magisk_tmp()).append_path("magisk32");
            magisk32.copy_to(tmp).log_ok();
        }
        let magiskpolicy = cstr!(concatcp!(DATABIN, "/magiskpolicy"));
        if magiskpolicy.exists() {
            let tmp = buf
                .append_path(get_magisk_tmp())
                .append_path("magiskpolicy");
            magiskpolicy.copy_to(tmp).log_ok();
        }

        true
    }

    fn post_fs_data(&self) -> bool {
        setup_logfile();
        info!("** post-fs-data mode running");

        // Check secure dir
        if !cstr!(SECURE_DIR).exists() {
            error!("* {} is not present, abort", SECURE_DIR);
            return true;
        }

        self.prune_su_access();

        if self.is_headless {
            self.set_db_setting(DbEntryKey::SuMultiuserMode, MultiuserMode::User as i32)
                .log_ok();
        }

        if !self.setup_magisk_env() {
            error!("* Magisk environment incomplete, abort");
            return true;
        }

        // Check safe mode
        let boot_cnt = self.get_db_setting(DbEntryKey::BootloopCount);
        self.set_db_setting(DbEntryKey::BootloopCount, boot_cnt + 1)
            .log()
            .ok();
        let safe_mode = boot_cnt >= 2
            || get_prop(cstr!("persist.sys.safemode")) == "1"
            || get_prop(cstr!("ro.sys.safemode")) == "1"
            || check_key_combo();

        if safe_mode {
            info!("* Safe mode triggered");
            // Disable all modules and zygisk so next boot will be clean
            disable_modules();
            self.set_db_setting(DbEntryKey::ZygiskConfig, 0).log_ok();
            return true;
        }

        // Load kernel modules before running any module scripts so that
        // boot scripts and early services can use them. KernelPatch LKM is
        // enabled by default unless explicitly turned off in the database.
        // Materialize the integrated kpatch userspace binary before any
        // KPatch hook or module script runs, so the KPatch-Next integration
        // works out of the box without depending on the app having extracted
        // its runtime first.
        ensure_kpatch_bin();
        let kpatch_enabled = self.get_db_setting(DbEntryKey::KpatchLkm) != 0;
        crate::kmod::load_kernel_modules(kpatch_enabled);
        // AVC log spoofing is part of the built-in hiding layer and is
        // enabled unless explicitly turned off in settings.
        let avc_spoof_enabled = self.get_db_setting(DbEntryKey::AvcSpoof) != 0;
        crate::kmod::apply_avc_spoof(avc_spoof_enabled);
        run_kpatch_hook("post-fs-data.sh", true);

        exec_common_scripts(cstr!("post-fs-data"));
        self.zygisk_enabled.store(
            self.get_db_setting(DbEntryKey::ZygiskConfig) != 0,
            Ordering::Release,
        );
        initialize_denylist();
        self.handle_modules();
        clean_mounts();
        crate::module::sanitize_exposed_mounts();

        false
    }

    fn late_start(&self) {
        setup_logfile();
        info!("** late_start service mode running");

        exec_common_scripts(cstr!("service"));
        if let Some(module_list) = self.module_list.get() {
            exec_module_scripts(cstr!("service"), module_list);
        }
        crate::module::sanitize_exposed_mounts();
        // KPM loading, rehook and package exclude list are applied by the
        // ported KPatch-Next service hook. It waits for boot completion, so
        // launch it detached instead of blocking late_start.
        run_kpatch_hook("service.sh", false);
    }

    fn boot_complete(&self) {
        setup_logfile();
        info!("** boot-complete triggered");

        // At this point it's safe to create the folder
        let secure_dir = cstr!(SECURE_DIR);
        if !secure_dir.exists() {
            secure_dir.mkdir(0o700).log_ok();
        }

        // Reset the bootloop counter once we have boot-complete
        self.set_db_setting(DbEntryKey::BootloopCount, 0).log_ok();
        if self.is_headless {
            self.set_db_setting(DbEntryKey::SuMultiuserMode, MultiuserMode::User as i32)
                .log_ok();
        }

        setup_preinit_dir();
        if self.zygisk_enabled.load(Ordering::Relaxed) {
            self.zygisk.lock().reset(true);
        }
    }

    pub fn boot_stage_handler(&self, client: UnixStream, code: RequestCode) {
        // Make sure boot stage execution is always serialized
        let mut state = self.boot_stage_lock.lock();

        match code {
            RequestCode::POST_FS_DATA
                if check_data() && !state.contains(BootState::PostFsDataDone) =>
            {
                if self.post_fs_data() {
                    state.insert(BootState::SafeMode);
                }
                state.insert(BootState::PostFsDataDone);
            }
            RequestCode::LATE_START => {
                drop(client);
                if state.contains(BootState::PostFsDataDone) && !state.contains(BootState::SafeMode)
                {
                    self.late_start();
                    state.insert(BootState::LateStartDone);
                }
            }
            RequestCode::BOOT_COMPLETE => {
                drop(client);
                if state.contains(BootState::PostFsDataDone) {
                    state.insert(BootState::BootComplete);
                    self.boot_complete()
                }
            }
            _ => {}
        }
    }
}

const KPATCH_RUNTIME_DIR: &str = "/data/adb/magisk/kp-next/runtime";
const KPATCH_LEGACY_RUNTIME_DIR: &str = "/data/adb/kp-next/runtime";
const KPATCH_MODULE_DIR: &str = "/data/adb/modules/KPatch-Next";

// The integrated kpatch userspace binary (aarch64) shipped with the Magisk
// app. Embedding it here makes the KPatch-Next integration self-contained:
// boot hooks (`kpatch event`, KPM autoload, rehook, package exclude) work
// even when the app has never extracted its bundled runtime.
const KPATCH_BIN_BYTES: &[u8] =
    include_bytes!("../../../app/apk/src/main/assets/kpatch/runtime/bin/kpatch");

fn ensure_kpatch_bin() {
    if !cfg!(target_arch = "aarch64") {
        return;
    }
    let dir = std::path::Path::new(KPATCH_RUNTIME_DIR).join("bin");
    if let Err(e) = fs::create_dir_all(&dir) {
        warn!("kpatch: failed to create {}: {e}", dir.display());
        return;
    }
    // Make sure the runtime helpers can find Magisk's own busybox.
    let busybox = dir.join("busybox");
    if !busybox.exists() {
        let target = format!("{}/busybox", get_magisk_tmp().as_str());
        let _ = std::os::unix::fs::symlink(target, &busybox);
    }
    let path = dir.join("kpatch");
    let up_to_date = fs::metadata(&path)
        .map(|m| m.len() == KPATCH_BIN_BYTES.len() as u64)
        .unwrap_or(false);
    if !up_to_date {
        if let Err(e) = fs::write(&path, KPATCH_BIN_BYTES) {
            warn!("kpatch: failed to write {}: {e}", path.display());
            return;
        }
        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o755));
        info!(
            "kpatch: materialized integrated kpatch binary at {}",
            path.display()
        );
    }
}

// If the standalone KPatch-Next Magisk module is installed and enabled, let
// its own scripts drive boot behaviour to avoid loading KPMs twice. Otherwise
// run the hooks from the runtime extracted by the Magisk app.
fn run_kpatch_hook(script: &str, wait: bool) {
    let module_dir = std::path::Path::new(KPATCH_MODULE_DIR);
    if module_dir.is_dir() && !module_dir.join("disable").exists() {
        return;
    }
    let path = [KPATCH_RUNTIME_DIR, KPATCH_LEGACY_RUNTIME_DIR]
        .iter()
        .map(|dir| format!("{dir}/{script}"))
        .find(|p| std::path::Path::new(p).is_file());
    let Some(path) = path else {
        return;
    };
    info!("* Running KPatch hook: {script}");
    if wait {
        if let Err(e) = Command::new("/system/bin/sh")
            .arg(&path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
        {
            warn!("* Failed to run KPatch hook {script}: {e}");
        }
    } else {
        // Double-fork through a short-lived shell so the long-running hook is
        // reparented to init and never leaves a zombie in magiskd.
        let cmd = format!("(/system/bin/sh '{path}' </dev/null >/dev/null 2>&1 &)");
        if let Err(e) = Command::new("/system/bin/sh")
            .arg("-c")
            .arg(cmd)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
        {
            warn!("* Failed to spawn KPatch hook {script}: {e}");
        }
    }
}

fn check_data() -> bool {
    if let Ok(file) = cstr!("/proc/mounts").open(OFlag::O_RDONLY | OFlag::O_CLOEXEC) {
        let mut mnt = false;
        BufReader::new(file).for_each_line(|line| {
            if line.contains(" /data ") && !line.contains("tmpfs") {
                mnt = true;
                return false;
            }
            true
        });
        if !mnt {
            return false;
        }
        let crypto = get_prop(cstr!("ro.crypto.state"));
        return if !crypto.is_empty() {
            if crypto != "encrypted" {
                // Unencrypted, we can directly access data
                true
            } else {
                // Encrypted, check whether vold is started
                !get_prop(cstr!("init.svc.vold")).is_empty()
            }
        } else {
            // ro.crypto.state is not set, assume it's unencrypted
            true
        };
    }
    false
}
