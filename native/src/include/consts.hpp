#pragma once

#include <string>

#define JAVA_PACKAGE_NAME "com.topjohnwu.magisk"
#define APP_DATA_DIR    "/data/user_de"
#define SECURE_DIR      "/data/adb"
#define MODULEROOT      SECURE_DIR "/modules"
#define DATABIN         SECURE_DIR "/magisk"
#define MAGISKDB        SECURE_DIR "/magisk.db"

// tmpfs paths
// The internal directory inside the Magisk tmpfs is named with a random token
// generated on every boot, so no fixed path can be used to fingerprint Magisk.
// magiskinit creates the directory and exposes its name through get_intlroot();
// every other process discovers it dynamically from the tmpfs contents.
const char *get_intlroot();
inline std::string intl_path(const char *sub = "") {
    std::string path = get_intlroot();
    if (sub && *sub) {
        if (!path.empty())
            path += '/';
        path += sub;
    }
    return path;
}

constexpr const char *applet_names[] = { "su", "resetprop", nullptr };

#define POST_FS_DATA_WAIT_TIME       40
#define POST_FS_DATA_SCRIPT_MAX_TIME 35

// Unconstrained domain the daemon and root processes run in
#define SEPOL_PROC_DOMAIN   "magisk"
#define MAGISK_PROC_CON     "u:r:" SEPOL_PROC_DOMAIN ":s0"
// Unconstrained file type that anyone can access
#define SEPOL_FILE_TYPE     "magisk_file"
#define MAGISK_FILE_CON     "u:object_r:" SEPOL_FILE_TYPE ":s0"
