// SPDX-License-Identifier: Apache-2.0
// Disposable signed host/service for qualification of the Python worker.
#include <errno.h>
#include <fcntl.h>
#include <libproc.h>
#include <limits.h>
#include <mach-o/dyld.h>
#include <signal.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>
#include <xpc/xpc.h>

#define SERVICE_ID "ai.minutus.qualification.python.worker"
#define HOST_ID "ai.minutus.qualification.python"

#ifdef SERVICE
static int own_path(char path[PATH_MAX]) {
    uint32_t size = PATH_MAX;
    return _NSGetExecutablePath(path, &size) == 0;
}

static int expected_host(xpc_connection_t peer) {
    char image[PATH_MAX], process[PROC_PIDPATHINFO_MAXSIZE];
    if (!own_path(image) || proc_pidpath(xpc_connection_get_pid(peer), process, sizeof(process)) <= 0)
        return 0;
    char *suffix = strstr(image, "/Contents/XPCServices/");
    if (suffix == NULL) return 0;
    const char host[] = "/Contents/MacOS/host";
    if ((size_t)(suffix - image) + sizeof(host) > sizeof(image)) return 0;
    memcpy(suffix, host, sizeof(host));
    return strcmp(image, process) == 0;
}

static int wait_for_run(pid_t child) {
    const struct timespec delay = {.tv_nsec = 10000000};
    int status = 0;
    for (int attempt = 0; attempt < 2000; ++attempt) {
        pid_t reaped = waitpid(child, &status, WNOHANG);
        if (reaped == child) {
            if (WIFSIGNALED(status)) return 128 + WTERMSIG(status);
            return WIFEXITED(status) ? WEXITSTATUS(status) : 74;
        }
        if (reaped < 0 && errno != EINTR) return 74;
        nanosleep(&delay, NULL);
    }
    // Qualification uses synchronous Poppler children. On timeout signal the
    // test worker's group before reaping its leader.
    (void)kill(-child, SIGKILL);
    (void)kill(child, SIGKILL);
    while (waitpid(child, &status, 0) < 0 && errno == EINTR) {}
    return 74;
}

static int open_scratch_log(const char *path) {
    int root = open(path, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
    if (root < 0) return -1;
    struct stat status;
    int output = -1;
    if (fstat(root, &status) == 0 && status.st_uid == geteuid() && (status.st_mode & 077) == 0)
        output = openat(root, "outputs", O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC);
    close(root);
    if (output < 0) return -1;
    int log = -1;
    if (unlinkat(output, "worker.log", 0) == 0 || errno == ENOENT)
        log = openat(output, "worker.log", O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
    close(output);
    return log;
}

static int launch_worker(xpc_object_t values) {
    if (values == NULL || xpc_get_type(values) != XPC_TYPE_ARRAY) return 64;
    size_t count = xpc_array_get_count(values);
    if (count < 2 || count > 66) return 64;
    char image[PATH_MAX];
    if (!own_path(image)) return 70;
    char *filename = strrchr(image, '/');
    const char worker[] = "/minutus-python-skill";
    if (filename == NULL || (size_t)(filename - image) + sizeof(worker) > sizeof(image)) return 70;
    memcpy(filename, worker, sizeof(worker));

    char *arguments[68] = {image};
    size_t total = 0;
    for (size_t index = 0; index < count; ++index) {
        const char *value = xpc_array_get_string(values, index);
        if (value == NULL || (total += strlen(value)) > PATH_MAX + 16 * 1024) return 64;
        arguments[index + 1] = (char *)value;
    }
    posix_spawn_file_actions_t actions;
    posix_spawnattr_t attributes;
    if (posix_spawn_file_actions_init(&actions) != 0) return 70;
    if (posix_spawnattr_init(&attributes) != 0) {
        posix_spawn_file_actions_destroy(&actions);
        return 70;
    }
    char *environment[] = {NULL};
    pid_t child = 0;
    int log = open_scratch_log(arguments[1]);
    // The qualification caller owns the scratch directory. Use a null stream
    // and a bounded scratch log, never communication handles from the caller.
    int ok = log > 2 && posix_spawn_file_actions_addopen(&actions, 0, "/dev/null", O_RDONLY, 0) == 0 &&
        posix_spawn_file_actions_adddup2(&actions, log, 1) == 0 &&
        posix_spawn_file_actions_adddup2(&actions, 1, 2) == 0 &&
        posix_spawnattr_setpgroup(&attributes, 0) == 0 &&
        posix_spawnattr_setflags(&attributes, POSIX_SPAWN_CLOEXEC_DEFAULT | POSIX_SPAWN_SETPGROUP) == 0 &&
        posix_spawn(&child, image, &actions, &attributes, arguments, environment) == 0;
    if (log >= 0) close(log);
    posix_spawnattr_destroy(&attributes);
    posix_spawn_file_actions_destroy(&actions);
    return ok ? wait_for_run(child) : 70;
}

static void on_peer(xpc_connection_t peer) {
    if (xpc_connection_set_peer_code_signing_requirement(peer, "identifier \"" HOST_ID "\"") != 0)
        return;
    xpc_connection_set_event_handler(peer, ^(xpc_object_t request) {
        if (xpc_get_type(request) != XPC_TYPE_DICTIONARY || !expected_host(peer)) return;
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
