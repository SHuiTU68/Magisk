#include <sys/wait.h>
#include <sys/mount.h>

#include <core.hpp>

#include "deny.hpp"

using namespace std;

[[noreturn]] static void usage() {
    fprintf(stderr,
R"EOF(DenyList Config CLI

Usage: magisk --denylist [action [arguments...] ]
Actions:
   status          Return the enforcement status
   enable          Enable denylist enforcement
   disable         Disable denylist enforcement
   add PKG [PROC]  Add a new target to the denylist
   rm PKG [PROC]   Remove target(s) from the denylist
   ls              Print the current denylist
   exec CMDs...    Execute commands in isolated mount
                   namespace and do all unmounts

)EOF");
    exit(1);
}

void denylist_handler(int client) {
    if (client < 0) {
        revert_unmount();
        return;
    }

    int req = read_int(client);
    int res = DenyResponse::ERROR;

    switch (req) {
    case DenyRequest::ENFORCE:
        res = enable_deny();
        break;
    case DenyRequest::DISABLE:
        res = disable_deny();
        break;
    case DenyRequest::ADD:
        res = add_list(client);
        break;
    case DenyRequest::REMOVE:
        res = rm_list(client);
        break;
    case DenyRequest::LIST:
        ls_list(client);
        return;
    case DenyRequest::STATUS:
        res = denylist_enforced ? DenyResponse::ENFORCED : DenyResponse::NOT_ENFORCED;
        break;
    default:
        // Unknown request code
        break;
    }
    write_int(client, res);
    close(client);
}

int denylist_cli(rust::Vec<rust::String> &args) {
    if (args.empty())
        usage();

    // Convert rust strings into c strings
    size_t argc = args.size();
    std::vector<const char *> argv;
    ranges::transform(args, std::back_inserter(argv), [](rust::String &arg) { return arg.c_str(); });
    // End with nullptr
    argv.push_back(nullptr);

    int req;
    if (argv[0] == "enable"sv)
        req = DenyRequest::ENFORCE;
    else if (argv[0] == "disable"sv)
        req = DenyRequest::DISABLE;
    else if (argv[0] == "add"sv)
        req = DenyRequest::ADD;
    else if (argv[0] == "rm"sv)
        req = DenyRequest::REMOVE;
    else if (argv[0] == "ls"sv)
        req = DenyRequest::LIST;
    else if (argv[0] == "status"sv)
        req = DenyRequest::STATUS;
    else if (argv[0] == "exec"sv && argc > 1) {
        xunshare(CLONE_NEWNS);
        xmount(nullptr, "/", nullptr, MS_PRIVATE | MS_REC, nullptr);
        revert_unmount();
        execvp(argv[1], (char **) argv.data() + 1);
        exit(1);
    } else {
        usage();
    }

    // Send request
    int fd = connect_daemon(RequestCode::DENYLIST);
    write_int(fd, req);
    if (req == DenyRequest::ADD || req == DenyRequest::REMOVE) {
        write_string(fd, argv[1]);
        write_string(fd, argv[2] ? argv[2] : "");
    }

    // Get response
    int res = read_int(fd);
    if (res < 0 || res >= DenyResponse::END)
        res = DenyResponse::ERROR;
    switch (res) {
    case DenyResponse::NOT_ENFORCED:
        fprintf(stderr, "Denylist is not enforced\n");
        goto return_code;
    case DenyResponse::ENFORCED:
        fprintf(stderr, "Denylist is enforced\n");
        goto return_code;
    case DenyResponse::ITEM_EXIST:
        fprintf(stderr, "Target already exists in denylist\n");
        goto return_code;
    case DenyResponse::ITEM_NOT_EXIST:
        fprintf(stderr, "Target does not exist in denylist\n");
        goto return_code;
    case DenyResponse::NO_NS:
        fprintf(stderr, "The kernel does not support mount namespace\n");
        goto return_code;
    case DenyResponse::INVALID_PKG:
        fprintf(stderr, "Invalid package / process name\n");
        goto return_code;
    case DenyResponse::ERROR:
        fprintf(stderr, "deny: Daemon error\n");
        return -1;
    case DenyResponse::OK:
        break;
    default:
        __builtin_unreachable();
    }

    if (req == DenyRequest::LIST) {
        string out;
        for (;;) {
            read_string(fd, out);
            if (out.empty())
                break;
            printf("%s\n", out.data());
        }
    }

return_code:
    return req == DenyRequest::STATUS ? res != DenyResponse::ENFORCED : res != DenyResponse::OK;
}

// ----------------------------- SuList CLI -----------------------------

[[noreturn]] static void sulist_usage() {
    fprintf(stderr,
R"EOF(SuList Config CLI

Usage: magisk --sulist [action [arguments...] ]
Actions:
   mode <0|1>        Enable/disable sulist inversion mode
   status            Show whether sulist mode is on
   add PKG           Add a package to the sulist (whitelisted / not hidden)
   rm PKG            Remove a package from the sulist
   ls                Print the current sulist
   exclude add PKG   Add a system app to the never-hide exclusion list
   exclude rm PKG    Remove a system app from the exclusion list
   exclude ls        Print the exclusion list
   reload            Reload sulist/exclusion configuration from /data/adb

)EOF");
    exit(1);
}

static void file_add_line(const char *path, const char *line) {
    FILE *f = fopen(path, "a");
    if (!f)
        return;
    fprintf(f, "%s\n", line);
    fclose(f);
}

static void file_rm_line(const char *path, const char *line) {
    FILE *f = fopen(path, "r");
    if (!f)
        return;
    char tmp[PATH_MAX];
    snprintf(tmp, sizeof(tmp), "%s.tmp", path);
    FILE *out = fopen(tmp, "w");
    if (!out) {
        fclose(f);
        return;
    }
    char buf[256];
    size_t ll = strlen(line);
    while (fgets(buf, sizeof(buf), f)) {
        int len = (int) strlen(buf);
        while (len > 0 && (buf[len - 1] == '\n' || buf[len - 1] == '\r'))
            buf[--len] = 0;
        if (len == (int) ll && strncmp(buf, line, ll) == 0)
            continue;
        fprintf(out, "%s\n", buf);
    }
    fclose(f);
    fclose(out);
    rename(tmp, path);
}

static void file_print(const char *path) {
    FILE *f = fopen(path, "r");
    if (!f)
        return;
    char buf[256];
    while (fgets(buf, sizeof(buf), f))
        fputs(buf, stdout);
    fclose(f);
}

int sulist_cli(rust::Vec<rust::String> &args) {
    if (args.empty())
        sulist_usage();

    size_t argc = args.size();
    std::vector<const char *> argv;
    ranges::transform(args, std::back_inserter(argv), [](rust::String &arg) { return arg.c_str(); });
    argv.push_back(nullptr);

    const char *cmd = argv[0];
    const char *sulist_file = "/data/adb/sulist";
    const char *exclude_file = "/data/adb/sulist_exclude";

    // Push on-disk changes into the daemon (where is_deny_target actually
    // runs), so runtime edits take effect without a reboot.
    auto reload_daemon = []() {
        int fd = connect_daemon(RequestCode::SULIST);
        write_int(fd, 0); // RELOAD
        read_int(fd);
        close(fd);
    };

    if (strcmp(cmd, "mode") == 0) {
        if (argc < 2)
            sulist_usage();
        int on = (strcmp(argv[1], "1") == 0) ? 1 : 0;
        FILE *f = fopen("/data/adb/sulist_mode", "w");
        if (f) {
            fputc(on ? '1' : '0', f);
            fclose(f);
        }
        reload_daemon();
        fprintf(stderr, "sulist mode %s\n", on ? "enabled" : "disabled");
        return 0;
    }
    if (strcmp(cmd, "status") == 0) {
        FILE *f = fopen("/data/adb/sulist_mode", "r");
        bool on = false;
        if (f) {
            char c = 0;
            if (fread(&c, 1, 1, f) > 0 && c == '1')
                on = true;
            fclose(f);
        }
        fprintf(stderr, "sulist mode: %s\n", on ? "on" : "off");
        return 0;
    }
    if (strcmp(cmd, "reload") == 0) {
        reload_daemon();
        fprintf(stderr, "sulist config reloaded\n");
        return 0;
    }
    if (strcmp(cmd, "add") == 0 || strcmp(cmd, "rm") == 0) {
        if (argc < 2)
            sulist_usage();
        if (strcmp(cmd, "add") == 0)
            file_add_line(sulist_file, argv[1]);
        else
            file_rm_line(sulist_file, argv[1]);
        reload_daemon();
        return 0;
    }
    if (strcmp(cmd, "ls") == 0) {
        file_print(sulist_file);
        return 0;
    }
    if (strcmp(cmd, "exclude") == 0) {
        if (argc < 2)
            sulist_usage();
        const char *sub = argv[1];
        if (strcmp(sub, "add") == 0) {
            if (argc < 3)
                sulist_usage();
            file_add_line(exclude_file, argv[2]);
            reload_daemon();
        } else if (strcmp(sub, "rm") == 0) {
            if (argc < 3)
                sulist_usage();
            file_rm_line(exclude_file, argv[2]);
            reload_daemon();
        } else if (strcmp(sub, "ls") == 0) {
            file_print(exclude_file);
        } else {
            sulist_usage();
        }
        return 0;
    }
    sulist_usage();
    return 0;
}

// Daemon side: reload sulist/exclusion config in the daemon process so the
// hide decision (update_deny_flags -> is_deny_target, which runs in magiskd)
// picks up on-disk changes made by `magisk --sulist ...`.
void sulist_handler(int client) {
    if (client < 0)
        return;
    int req = read_int(client);
    int res = DenyResponse::ERROR;
    if (req == 0) { // RELOAD
        initialize_sulist();
        res = DenyResponse::OK;
    }
    write_int(client, res);
    close(client);
}
