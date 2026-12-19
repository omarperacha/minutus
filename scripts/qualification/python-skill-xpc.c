// SPDX-License-Identifier: Apache-2.0
// Disposable signed host/service for qualification of the Python worker.
#include <errno.h>
#include <fcntl.h>
#include <libproc.h>
#include <limits.h>
#include <mach-o/dyld.h>
#include <removefile.h>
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

#include "../../crates/worker-transport/python-qualification/files.h"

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

static int wait_for_run(pid_t child, uint64_t deadline, int cancel) {
    const struct timespec delay = {.tv_nsec = 10000000};
    int status = 0;
    while (millis() < deadline && !py_cancelled(cancel)) {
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

static int spawn_worker(char *const arguments[], const char *capture, uint64_t deadline, int cancel) {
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
    int ok = millis() < deadline && log > 2 && output > 2 && !py_cancelled(cancel) &&
        posix_spawn_file_actions_addopen(&actions, 0, "/dev/null", O_RDONLY, 0) == 0 &&
        posix_spawn_file_actions_adddup2(&actions, output, 1) == 0 &&
        posix_spawn_file_actions_adddup2(&actions, log, 2) == 0 &&
        posix_spawnattr_setflags(&attributes, POSIX_SPAWN_CLOEXEC_DEFAULT) == 0 &&
        posix_spawn(&child, arguments[0], &actions, &attributes, arguments, environment) == 0;
    if (output >= 0 && output != log) close(output);
    if (log >= 0) close(log);
    posix_spawnattr_destroy(&attributes);
    posix_spawn_file_actions_destroy(&actions);
    return ok ? wait_for_run(child, deadline, cancel) : 70;
}

static bool stage_file(const char *root, const char *relative, int source, off_t size, int cancel) {
    char path[PATH_MAX];
    if (snprintf(path, sizeof(path), "%s/%s", root, relative) >= (int)sizeof(path)) return false;
    for (char *part = path + strlen(root) + 1; (part = strchr(part, '/')) != NULL; ++part) {
        *part = '\0';
        bool created = mkdir(path, 0700) == 0 || errno == EEXIST;
        *part = '/';
        if (!created) return false;
    }
    int target = open(path, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0400);
    if (target < 0) return false;
    bool copied = py_copy(source, target, 0, size, cancel);
    close(target);
    return copied;
}

static bool stage_files(const char *root, xpc_object_t files, int cancel, uint64_t deadline) {
    const char *directories[] = {"outputs", "outputs/original", "outputs/filled", "support", "inputs"};
    for (size_t i = 0; i < sizeof(directories)/sizeof(*directories); ++i) {
        char path[PATH_MAX];
        if (snprintf(path, sizeof(path), "%s/%s", root, directories[i]) >= (int)sizeof(path) ||
            mkdir(path, 0700) != 0) return false;
    }
    if (files == NULL || xpc_get_type(files) != XPC_TYPE_DICTIONARY ||
        xpc_dictionary_get_count(files) > PY_FILE_COUNT) return false;
    __block off_t remaining = PY_INPUT_TOTAL, skill = 32 * PY_MIB, inputs = 16 * PY_MIB;
    return xpc_dictionary_apply(files, ^bool(const char *name, xpc_object_t file) {
        off_t limit = py_input_limit(name);
        if (!limit || py_cancelled(cancel) || millis() >= deadline || xpc_get_type(file) != XPC_TYPE_FD)
            return false;
        int fd = xpc_fd_dup(file);
        if (fd < 0) return false;
        off_t size;
        off_t *group = strncmp(name, "skill/", 6) == 0 ? &skill : strncmp(name, "inputs/", 7) == 0 ? &inputs : NULL;
        bool ok = py_regular_read(fd, limit, &size) && size <= remaining && (group == NULL || size <= *group) &&
            stage_file(root, name, fd, size, cancel);
        if (ok) {
            remaining -= size;
            if (group != NULL) *group -= size;
        }
        close(fd);
        return ok;
    });
}

static void collect_outputs(const char *root, int status, xpc_object_t outputs) {
    for (size_t i = 0; i < sizeof(py_outputs)/sizeof(*py_outputs); ++i) {
        const char *relative = py_outputs[i];
        if (status != 0 && strcmp(relative, "outputs/worker.log") != 0) continue;
        char path[PATH_MAX];
        if (snprintf(path, sizeof(path), "%s/%s", root, relative) >= (int)sizeof(path)) continue;
        int fd = open(path, O_RDONLY | O_NONBLOCK | O_NOFOLLOW | O_CLOEXEC);
        if (fd < 0) continue;
        off_t size;
        if (py_regular_read(fd, py_output_limit(relative), &size)) xpc_dictionary_set_fd(outputs, relative, fd);
        close(fd);
    }
}

static int launch_worker(xpc_object_t values, const char *scratch, uint64_t deadline, int cancel) {
    if (values == NULL || xpc_get_type(values) != XPC_TYPE_ARRAY) return 64;
    size_t count = xpc_array_get_count(values);
    if (count < 2 || count > 66) return 64;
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

    char *arguments[70] = {image, (char *)scratch};
    size_t total = 0;
    for (size_t index = 0; index < count; ++index) {
        const char *value = xpc_array_get_string(values, index);
        if (value == NULL || (total += strlen(value)) > PATH_MAX + 16 * 1024) return 64;
        arguments[index + (index == 0 ? 2 : 3)] = (char *)value;
    }
    arguments[3] = canonical;
    if (strcmp(arguments[2], "render") == 0) {
        if (count != 4 || strcmp(arguments[4], "skill/scripts/convert_pdf_to_images.py") != 0)
            return 64;
        char *info[] = {image, arguments[1], "pdfinfo", arguments[5], NULL};
        char *ppm[] = {image, arguments[1], "ppm", arguments[5], NULL};
        int status = spawn_worker(info, "pdfinfo", deadline, cancel);
        if (status != 0) return status;
        status = spawn_worker(ppm, "pages.ppm", deadline, cancel);
        if (status != 0) return status;
    } else if (strcmp(arguments[2], "python") != 0) {
        return 64;
    }
    return spawn_worker(arguments, NULL, deadline, cancel);
}

static int run_request(xpc_object_t request, xpc_object_t outputs) {
    if (xpc_dictionary_get_count(request) != 3) return 64;
    int cancel = xpc_dictionary_dup_fd(request, "cancel");
    if (cancel < 0) return 64;
    struct stat state;
    uint64_t started = millis();
    int status = 70;
    char scratch[] = "/private/tmp/minutus-python-worker.XXXXXX";
    if (fstat(cancel, &state) == 0 && S_ISFIFO(state.st_mode) &&
        started <= UINT64_MAX - 20000 && !py_cancelled(cancel) && mkdtemp(scratch) != NULL) {
        uint64_t deadline = started + 20000;
        if (stage_files(scratch, xpc_dictionary_get_value(request, "files"), cancel, deadline))
            status = launch_worker(xpc_dictionary_get_value(request, "arguments"), scratch, deadline, cancel);
        if (!py_cancelled(cancel)) collect_outputs(scratch, status, outputs);
        if (removefile(scratch, NULL, REMOVEFILE_RECURSIVE) != 0) status = 70;
    }
    close(cancel);
    return status;
}

static void on_peer(xpc_connection_t peer) {
    if (!require_packaged_host(peer)) return;
    xpc_connection_set_event_handler(peer, ^(xpc_object_t request) {
        if (xpc_get_type(request) != XPC_TYPE_DICTIONARY) return;
        xpc_object_t reply = xpc_dictionary_create_reply(request);
        if (reply == NULL) return;
        xpc_object_t outputs = xpc_dictionary_create(NULL, NULL, 0);
        int status = run_request(request, outputs);
        if (status != 0)
            for (size_t i = 0; i < sizeof(py_outputs)/sizeof(*py_outputs); ++i)
                if (strcmp(py_outputs[i], "outputs/worker.log") != 0) xpc_dictionary_set_value(outputs, py_outputs[i], NULL);
        xpc_dictionary_set_value(reply, "outputs", outputs);
        xpc_release(outputs);
        xpc_dictionary_set_int64(reply, "status", status);
        xpc_connection_send_message(peer, reply);
        xpc_release(reply);
    });
    xpc_connection_resume(peer);
}

int main(void) { xpc_main(on_peer); }
#else
extern int mp_connect_run(const char *, const char *, const char *const *, size_t,
                          bool (*)(const void *), const void *);

static bool fixture_cancelled(const void *context) {
    return access(context, F_OK) == 0;
}

int main(int argc, char **argv) {
    alarm(30);
    const char *hash = getenv("MINUTUS_PYTHON_SERVICE_CDHASH");
    if (argc < 4 || hash == NULL || strlen(hash) != 40 || strspn(hash, "0123456789abcdef") != 40)
        return 64;
    char requirement[64];
    snprintf(requirement, sizeof(requirement), "cdhash H\"%s\"", hash);
    char cancellation[PATH_MAX];
    if (snprintf(cancellation, sizeof(cancellation), "%s/support/cancel", argv[1]) >= (int)sizeof(cancellation)) return 64;
    int status = mp_connect_run(SERVICE_ID, requirement, (const char *const *)(argv + 1),
                                (size_t)argc - 1, fixture_cancelled, cancellation);
    return status == -3 ? 74 : status < 0 ? 73 : status;
}
#endif
