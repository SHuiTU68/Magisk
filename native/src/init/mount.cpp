#include <set>
#include <ctime>
#include <cstdint>
#include <sys/mount.h>
#include <sys/sysmacros.h>
#include <libgen.h>

#include <base.hpp>
#include <consts.hpp>

#include "init.hpp"

using namespace std;

static string g_intlroot;
string random_name(size_t len);

const char *get_intlroot() {
    if (g_intlroot.empty())
        g_intlroot = random_name(10);
    return g_intlroot.c_str();
}

// Generate a random lowercase alphanumeric token from /dev/urandom.
string random_name(size_t len) {
    static constexpr char charset[] = "abcdefghijklmnopqrstuvwxyz0123456789";
    unsigned char buf[32];
    if (len == 0 || len > sizeof(buf))
        len = 10;
    bool ok = false;
    int fd = xopen("/dev/urandom", O_RDONLY | O_CLOEXEC);
    if (fd >= 0) {
        ok = xxread(fd, buf, len) == static_cast<int>(len);
        close(fd);
    }
    if (!ok) {
        timespec ts{};
        clock_gettime(CLOCK_REALTIME, &ts);
        uint64_t seed = uint64_t(ts.tv_sec) * 1000000000ULL + uint64_t(ts.tv_nsec) ^
                        (uint64_t(getpid()) << 32);
        for (size_t i = 0; i < len; ++i) {
            seed = seed * 6364136223846793005ULL + 1442695040888963407ULL;
            buf[i] = static_cast<unsigned char>(seed >> 33);
        }
    }
    string out;
    out.reserve(len);
    for (size_t i = 0; i < len; ++i)
        out += charset[buf[i] % (sizeof(charset) - 1)];
    return out;
}

struct devinfo {
    int major;
    int minor;
    char devname[32];
    char partname[32];
    char dmname[32];
};

static vector<devinfo> dev_list;

// When this boolean is set, this means we are currently
// running magiskinit on legacy SAR AVD emulator
bool avd_hack = false;

static void parse_device(devinfo *dev, const char *uevent) {
    dev->partname[0] = '\0';
    dev->dmname[0] = '\0';
    dev->devname[0] = '\0';
    parse_prop_file(uevent, [=](Utf8CStr key, Utf8CStr value) -> bool {
        if (key == "MAJOR")
            dev->major = parse_int(value);
        else if (key == "MINOR")
            dev->minor = parse_int(value);
        else if (key == "DEVNAME")
            strscpy(dev->devname, value.c_str(), sizeof(dev->devname));
        else if (key == "PARTNAME")
            strscpy(dev->partname, value.c_str(), sizeof(dev->partname));

        return true;
    });
}

void MagiskInit::collect_devices() const noexcept {
    char path[PATH_MAX];
    devinfo dev{};
    if (auto dir = xopen_dir("/sys/dev/block"); dir) {
        for (dirent *entry; (entry = readdir(dir.get()));) {
            if (entry->d_name == "."sv || entry->d_name == ".."sv)
                continue;
            sprintf(path, "/sys/dev/block/%s/uevent", entry->d_name);
            parse_device(&dev, path);
            sprintf(path, "/sys/dev/block/%s/dm/name", entry->d_name);
            if (access(path, F_OK) == 0) {
                auto name = rtrim(full_read(path));
                strscpy(dev.dmname, name.data(), sizeof(dev.dmname));
            }
            if (auto it = std::ranges::find_if(config.partition_map, [&](const auto &i) {
                return i.key == dev.devname;
            }); dev.partname[0] == '\0' && it != config.partition_map.end()) {
                // use androidboot.partition_map as partname fallback.
                strscpy(dev.partname, it->value.data(), sizeof(dev.partname));
            }
            dev_list.push_back(dev);
        }
    }
}

uint64_t MagiskInit::find_block(const char *partname) const noexcept {
    if (dev_list.empty())
        collect_devices();

    for (int tries = 0; tries < 3; ++tries) {
        for (auto &dev : dev_list) {
            const char *name;
            if (strcasecmp(dev.partname, partname) == 0)
                name = dev.partname;
            else if (strcasecmp(dev.dmname, partname) == 0)
                name = dev.dmname;
            else if (strcasecmp(dev.devname, partname) == 0)
                name = dev.devname;
            else
                continue;

            LOGD("Found %s: [%s] (%d, %d)\n", name, dev.devname, dev.major, dev.minor);
            return makedev(dev.major, dev.minor);
        }
        // Wait 10ms and try again
        usleep(10000);
        dev_list.clear();
        collect_devices();
    }

    // The requested partname does not exist
    return 0;
}

void MagiskInit::mount_preinit_dir() noexcept {
    if (preinit_dev.empty()) return;
    auto dev = find_block(preinit_dev.c_str());
    if (dev == 0) {
        LOGE("Cannot find preinit %s, abort!\n", preinit_dev.c_str());
        return;
    }
    xmknod(intl_path("device/preinit").data(), S_IFBLK | 0600, dev);
    auto mirror = intl_path("mirror");
    xmkdir(mirror.data(), 0);
    bool mounted = false;
    // First, find if it is already mounted
    std::string mnt_point;
    if (rust::is_device_mounted(dev, mnt_point)) {
        // Already mounted, just bind mount
        xmount(mnt_point.data(), mirror.data(), nullptr, MS_BIND, nullptr);
        mounted = true;
    }

    // Since we are mounting the block device directly, make sure to ONLY mount the partitions
    // as read-only, or else the kernel might crash due to crappy drivers.
    // After the device boots up, magiskd will properly symlink the correct path at
    // the preinit mirror as writable.
    if (mounted || mount(intl_path("device/preinit").data(), mirror.data(), "ext4", MS_RDONLY, nullptr) == 0 ||
        mount(intl_path("device/preinit").data(), mirror.data(), "f2fs", MS_RDONLY, nullptr) == 0) {
        string preinit_dir = resolve_preinit_dir(mirror.data());
        // Create bind mount
        auto preinit_mirr = intl_path("preinit");
        xmkdirs(preinit_mirr.data(), 0);
        if (access(preinit_dir.data(), F_OK)) {
            LOGW("empty preinit: %s\n", preinit_dir.data());
        } else {
            LOGD("preinit: %s\n", preinit_dir.data());
            xmount(preinit_dir.data(), preinit_mirr.data(), nullptr, MS_BIND, nullptr);
        }
        xumount2(mirror.data(), MNT_DETACH);
    } else {
        PLOGE("Mount preinit %s", preinit_dev.c_str());
        // Do NOT delete the block device. Even though we cannot mount it here,
        // it might get formatted later in the boot process.
    }
}

bool MagiskInit::mount_system_root() noexcept {
    LOGD("Mounting system_root\n");

    // there's no /dev in stub cpio
    xmkdir("/dev", 0777);

    dev_t dev;
    do {
        // Try legacy SAR dm-verity
        dev = find_block("vroot");
        if (dev > 0)
            goto mount_root;

        // Try NVIDIA naming scheme
        dev = find_block("APP");
        if (dev > 0)
            goto mount_root;

        // Try normal partname
        char sys_part[32];
        sprintf(sys_part, "system%s", config.slot.data());
        dev = find_block(sys_part);
        if (dev > 0)
            goto mount_root;

        // Poll forever if rootwait was given in cmdline
    } while (config.rootwait);

    // We don't really know what to do at this point...
    LOGE("Cannot find root partition, abort\n");
    exit(1);

mount_root:
    xmknod("/dev/root", S_IFBLK | 0600, dev);
    xmkdir("/system_root", 0755);

    if (xmount("/dev/root", "/system_root", "ext4", MS_RDONLY, nullptr)) {
        if (xmount("/dev/root", "/system_root", "erofs", MS_RDONLY, nullptr)) {
            // We don't really know what to do at this point...
            LOGE("Cannot mount root partition, abort\n");
            exit(1);
        }
    }

    rust::switch_root("/system_root");

    // Make dev writable
    xmount("tmpfs", "/dev", "tmpfs", 0, "mode=755");
    mount_list.emplace_back("/dev");

    bool is_two_stage = access("/system/bin/init", F_OK) == 0;
    LOGD("is_two_stage: [%d]\n", is_two_stage);

    // For API 28 AVD, it uses legacy SAR setup that requires
    // special hacks in magiskinit to work properly.
    if (!is_two_stage && config.emulator) {
        avd_hack = true;
        // These values are hardcoded for API 28 AVD
        auto vendor_dev = find_block("vendor");
        xmkdir("/dev/block", 0755);
        xmknod("/dev/block/vde1", S_IFBLK | 0600, vendor_dev);
        xmount("/dev/block/vde1", "/vendor", "ext4", MS_RDONLY, nullptr);
    }

    return is_two_stage;
}

void MagiskInit::setup_tmp(const char *path) noexcept {
    LOGD("Setup Magisk tmp at %s\n", path);
    chdir("/data");

    // A fresh random internal directory name is generated on every boot
    xmkdir(get_intlroot(), 0711);
    xmkdir(intl_path("device").data(), 0711);
    xmkdir(intl_path("worker").data(), 0);

    // Compatibility link with the stock Magisk internal directory name.
    // Tools such as Zygisk Next's magisk_compat expect paths like
    // "<magisk_tmp>/.magisk/busybox" and "<magisk_tmp>/.magisk/device/socket".
    xsymlink(get_intlroot(), ".magisk");

    // Publish the random name so non-root processes (such as the su client
    // spawned from an app) can find the internal directory without needing
    // to enumerate this 0711 tmpfs root.
    if (int fd = xopen(".n", O_CREAT | O_WRONLY | O_TRUNC | O_CLOEXEC, 0644); fd >= 0) {
        xwrite(fd, g_intlroot.data(), g_intlroot.size());
        fchmod(fd, 0644);
        close(fd);
    }

    mount_preinit_dir();

    cp_afc(".backup/.magisk", intl_path("config").data());
    rm_rf(".backup");

    // Create applet symlinks
    for (int i = 0; applet_names[i]; ++i)
        xsymlink("./magisk", applet_names[i]);
    xsymlink("./magiskpolicy", "supolicy");

    xmount(".", path, nullptr, MS_BIND, nullptr);

    chdir(path);

    // Prepare worker; use a random source name as well
    xmount(random_name(12).data(), intl_path("worker").data(), "tmpfs", 0, "mode=755");

    // Use isolated devpts if kernel support
    if (access("/dev/pts/ptmx", F_OK) == 0) {
        auto pts = intl_path("pts");
        xmkdirs(pts.data(), 0755);
        xmount("devpts", pts.data(), "devpts", MS_NOSUID | MS_NOEXEC, "newinstance");
        xmount(nullptr, pts.data(), nullptr, MS_PRIVATE, nullptr);
        auto ptmx = pts + "/ptmx";
        if (access(ptmx.data(), F_OK)) {
            umount2(pts.data(), MNT_DETACH);
            rmdir(pts.data());
        }
    }

    chdir("/");
}
