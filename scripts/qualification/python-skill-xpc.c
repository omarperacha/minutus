// SPDX-License-Identifier: Apache-2.0
// Disposable signed host/service for qualification of the Python worker.
#include <errno.h>
#include <fcntl.h>
#include <libproc.h>
#include <limits.h>
#include <mach-o/dyld.h>
#include <Security/Security.h>
#include <signal.h>
#include <spawn.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>
#include <xpc/xpc.h>

#ifndef SERVICE_ID
#define SERVICE_ID "ai.minutus.qualification.python.worker"
#endif
#ifndef HOST_EXECUTABLE
#define HOST_EXECUTABLE "host"
#endif

#ifdef SERVICE
static int own_path(char path[PATH_MAX]) {
    uint32_t size = PATH_MAX;
    return _NSGetExecutablePath(path, &size) == 0;
}

static int host_path(char image[PATH_MAX]) {
    if (!own_path(image)) return 0;
    char *suffix = strstr(image, "/Contents/XPCServices/");
    if (suffix == NULL) return 0;
    const char host[] = "/Contents/MacOS/" HOST_EXECUTABLE;
    if ((size_t)(suffix - image) + sizeof(host) > PATH_MAX) return 0;
    memcpy(suffix, host, sizeof(host));
    return 1;
}

static int require_packaged_host(xpc_connection_t peer) {
    char path[PATH_MAX], requirement[64];
    if (!host_path(path)) return 0;
    CFURLRef url = CFURLCreateFromFileSystemRepresentation(NULL, (const UInt8 *)path, strlen(path), false);
    SecStaticCodeRef code = NULL;
    CFDictionaryRef information = NULL;
    int ok = 0;
    if (url != NULL && SecStaticCodeCreateWithPath(url, kSecCSDefaultFlags, &code) == errSecSuccess &&
        SecStaticCodeCheckValidity(code, kSecCSStrictValidate, NULL) == errSecSuccess &&
        SecCodeCopySigningInformation(code, kSecCSSigningInformation, &information) == errSecSuccess) {
        CFDataRef digest = CFDictionaryGetValue(information, kSecCodeInfoUnique);
        if (digest != NULL && CFGetTypeID(digest) == CFDataGetTypeID() && CFDataGetLength(digest) == 20) {
            strcpy(requirement, "cdhash H\"");
            const UInt8 *bytes = CFDataGetBytePtr(digest);
            for (size_t i = 0; i < 20; ++i) snprintf(requirement + 9 + 2 * i, 3, "%02x", bytes[i]);
            strcpy(requirement + 49, "\"");
            ok = xpc_connection_set_peer_code_signing_requirement(peer, requirement) == 0;
        }
    }
    if (information != NULL) CFRelease(information);
    if (code != NULL) CFRelease(code);
    if (url != NULL) CFRelease(url);
    return ok;
}

static uint64_t millis(void) {
    struct timespec now = {0};
    if (clock_gettime(CLOCK_MONOTONIC, &now) != 0) return UINT64_MAX;
    return (uint64_t)now.tv_sec * 1000 + (uint64_t)now.tv_nsec / 1000000;
}

static int cancelled(int support) {
    struct stat marker;
    return fstatat(support, "cancel", &marker, AT_SYMLINK_NOFOLLOW) == 0 || errno != ENOENT;
}

static int wait_for_run(pid_t child, uint64_t deadline, int support) {
    const struct timespec delay = {.tv_nsec = 10000000};
    int status = 0;
    while (millis() < deadline && !cancelled(support)) {
        pid_t reaped = waitpid(child, &status, WNOHANG);
        if (reaped == child) {
            if (WIFSIGNALED(status)) return 128 + WTERMSIG(status);
            return WIFEXITED(status) ? WEXITSTATUS(status) : 74;
        }
        if (reaped < 0 && errno != EINTR) return 74;
        struct rusage_info_v0 usage = {0};
        if (proc_pid_rusage(child, RUSAGE_INFO_V0, (rusage_info_t *)&usage) == 0 &&
            (usage.ri_phys_footprint > 384 * 1024 * 1024 ||
             usage.ri_resident_size > 384 * 1024 * 1024)) break;
        nanosleep(&delay, NULL);
    }
    // Python and each renderer are independent supervised children.
    (void)kill(child, SIGKILL);
    while (waitpid(child, &status, 0) < 0 && errno == EINTR) {}
    return 74;
}

static int open_scratch_output(const char *path, const char *directory, const char *name) {
    int root = open(path, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
    if (root < 0) return -1;
    struct stat status;
    int output = -1;
    if (fstat(root, &status) == 0 && status.st_uid == geteuid() && (status.st_mode & 077) == 0)
        output = openat(root, directory, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
    close(root);
    if (output < 0) return -1;
    int log = -1;
    if (unlinkat(output, name, 0) == 0 || errno == ENOENT)
        log = openat(output, name, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
    close(output);
    return log;
}

static int spawn_worker(char *const arguments[], const char *capture, uint64_t deadline) {
    posix_spawn_file_actions_t actions;
    posix_spawnattr_t attributes;
    if (posix_spawn_file_actions_init(&actions) != 0) return 70;
    if (posix_spawnattr_init(&attributes) != 0) {
        posix_spawn_file_actions_destroy(&actions);
        return 70;
    }
    char *environment[] = {NULL};
    pid_t child = 0;
    int log = open_scratch_output(arguments[1], "outputs", "worker.log");
    int output = capture == NULL ? log : open_scratch_output(arguments[1], "support", capture);
    char support_path[PATH_MAX];
    int support = snprintf(support_path, sizeof(support_path), "%s/support", arguments[1]) < (int)sizeof(support_path)
        ? open(support_path, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC) : -1;
    int ok = millis() < deadline && log > 2 && output > 2 && support >= 0 && !cancelled(support) &&
        posix_spawn_file_actions_addopen(&actions, 0, "/dev/null", O_RDONLY, 0) == 0 &&
        posix_spawn_file_actions_adddup2(&actions, output, 1) == 0 &&
        posix_spawn_file_actions_adddup2(&actions, log, 2) == 0 &&
        posix_spawnattr_setflags(&attributes, POSIX_SPAWN_CLOEXEC_DEFAULT) == 0 &&
        posix_spawn(&child, arguments[0], &actions, &attributes, arguments, environment) == 0;
    if (output >= 0 && output != log) close(output);
    if (log >= 0) close(log);
    posix_spawnattr_destroy(&attributes);
    posix_spawn_file_actions_destroy(&actions);
    int result = ok ? wait_for_run(child, deadline, support) : 70;
    if (support >= 0) close(support);
    return result;
}

static int launch_worker(xpc_object_t values) {
    if (values == NULL || xpc_get_type(values) != XPC_TYPE_ARRAY) return 64;
    size_t count = xpc_array_get_count(values);
    if (count < 3 || count > 67) return 64;
    char image[PATH_MAX], adapter[PATH_MAX];
    if (!own_path(image)) return 70;
    char *filename = strrchr(image, '/');
    if (filename == NULL) return 70;
    *filename = '\0';
    if (snprintf(adapter, sizeof(adapter), "%s/../Resources", image) >= (int)sizeof(adapter)) return 70;
    char canonical[PATH_MAX];
    if (realpath(adapter, canonical) == NULL) return 70;
    const char worker[] = "/minutus-python-skill";
    if ((size_t)(filename - image) + sizeof(worker) > sizeof(image)) return 70;
    memcpy(filename, worker, sizeof(worker));

    char *arguments[70] = {image};
    size_t total = 0;
    for (size_t index = 0; index < count; ++index) {
        const char *value = xpc_array_get_string(values, index);
        if (value == NULL || (total += strlen(value)) > PATH_MAX + 16 * 1024) return 64;
        arguments[index + (index < 2 ? 1 : 2)] = (char *)value;
    }
    arguments[3] = canonical;
    uint64_t started = millis();
    if (started > UINT64_MAX - 20000) return 70;
    uint64_t deadline = started + 20000;
    if (strcmp(arguments[2], "render") == 0) {
        if (count != 5 || strcmp(arguments[4], "skill/scripts/convert_pdf_to_images.py") != 0)
            return 64;
        char *info[] = {image, arguments[1], "pdfinfo", arguments[5], NULL};
        char *ppm[] = {image, arguments[1], "ppm", arguments[5], NULL};
        int status = spawn_worker(info, "pdfinfo", deadline);
        if (status != 0) return status;
        status = spawn_worker(ppm, "pages.ppm", deadline);
        if (status != 0) return status;
    } else if (strcmp(arguments[2], "python") != 0) {
        return 64;
    }
    return spawn_worker(arguments, NULL, deadline);
}

static void on_peer(xpc_connection_t peer) {
    if (!require_packaged_host(peer)) return;
    xpc_connection_set_event_handler(peer, ^(xpc_object_t request) {
        if (xpc_get_type(request) != XPC_TYPE_DICTIONARY) return;
        xpc_object_t reply = xpc_dictionary_create_reply(request);
        if (reply == NULL) return;
        int status = xpc_dictionary_get_count(request) == 1
            ? launch_worker(xpc_dictionary_get_value(request, "arguments")) : 64;
        xpc_dictionary_set_int64(reply, "status", status);
        xpc_connection_send_message(peer, reply);
        xpc_release(reply);
    });
    xpc_connection_resume(peer);
}

int main(void) { xpc_main(on_peer); }
#else
int main(int argc, char **argv) {
    alarm(25);
    const char *hash = getenv("MINUTUS_PYTHON_SERVICE_CDHASH");
    if (argc < 3 || hash == NULL || strlen(hash) != 40 || strspn(hash, "0123456789abcdef") != 40)
        return 64;
    char requirement[64];
    snprintf(requirement, sizeof(requirement), "cdhash H\"%s\"", hash);
    xpc_connection_t connection = xpc_connection_create(SERVICE_ID, NULL);
    if (connection == NULL || xpc_connection_set_peer_code_signing_requirement(connection, requirement) != 0)
        return 70;
    xpc_connection_set_event_handler(connection, ^(xpc_object_t event) { (void)event; });
    xpc_connection_resume(connection);
    xpc_object_t request = xpc_dictionary_create(NULL, NULL, 0);
    xpc_object_t arguments = xpc_array_create(NULL, 0);
    for (int index = 1; index < argc; ++index) xpc_array_set_string(arguments, XPC_ARRAY_APPEND, argv[index]);
    xpc_dictionary_set_value(request, "arguments", arguments);
    xpc_object_t reply = xpc_connection_send_message_with_reply_sync(connection, request);
    xpc_object_t status = xpc_get_type(reply) == XPC_TYPE_DICTIONARY
        ? xpc_dictionary_get_value(reply, "status") : NULL;
    return status != NULL && xpc_get_type(status) == XPC_TYPE_INT64 ? (int)xpc_int64_get_value(status) : 73;
}
#endif
