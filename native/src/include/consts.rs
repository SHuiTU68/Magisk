#![allow(dead_code)]
use base::const_format::concatcp;

pub const POST_FS_DATA_WAIT_TIME: i32 = 40;
pub const APPLET_NAMES: &[&str] = &["su", "resetprop"];

pub const APP_PACKAGE_NAME: &str = "com.topjohnwu.magisk";

pub const LOGFILE: &str = "/cache/magisk.log";

// data paths
pub const APP_DATA_DIR: &str = "/data/user_de";
pub const SECURE_DIR: &str = "/data/adb";
pub const MODULEROOT: &str = concatcp!(SECURE_DIR, "/modules");
pub const MODULEUPGRADE: &str = concatcp!(SECURE_DIR, "/modules_update");
pub const DATABIN: &str = concatcp!(SECURE_DIR, "/magisk");
pub const MAGISKDB: &str = concatcp!(SECURE_DIR, "/magisk.db");

// tmpfs paths
// The internal directory inside the Magisk tmpfs has a random name generated
// on every boot. magiskinit creates it and every process discovers it at
// runtime, so no fixed path can be used to fingerprint Magisk.
pub fn intlroot() -> &'static str {
    use std::sync::OnceLock;
    static INTLROOT: OnceLock<String> = OnceLock::new();
    INTLROOT
        .get_or_init(|| crate::get_intlroot_name().to_owned())
        .as_str()
}

pub fn intl_path(sub: &str) -> String {
    format!("{}/{}", intlroot(), sub)
}

// Unconstrained domain the daemon and root processes run in
pub const SEPOL_PROC_DOMAIN: &str = "magisk";
pub const MAGISK_PROC_CON: &str = concatcp!("u:r:", SEPOL_PROC_DOMAIN, ":s0");
// Unconstrained file type that anyone can access
pub const SEPOL_FILE_TYPE: &str = "magisk_file";
pub const MAGISK_FILE_CON: &str = concatcp!("u:object_r:", SEPOL_FILE_TYPE, ":s0");
// Log pipe that only root and zygote can open
pub const SEPOL_LOG_TYPE: &str = "magisk_log_file";
pub const MAGISK_LOG_CON: &str = concatcp!("u:object_r:", SEPOL_LOG_TYPE, ":s0");
