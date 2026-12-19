// SPDX-License-Identifier: Apache-2.0
// Native packaged Python client. The service identity is pinned in the host image.
#include <dispatch/dispatch.h>
#include <fcntl.h>
#include <fts.h>
#include <limits.h>
#include <mach-o/dyld.h>
#include <mach-o/getsect.h>
#include <stdbool.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>
#include <xpc/xpc.h>

#include "files.h"

#define SERVICE "ai.minutus.worker.python"

#ifdef MINUTUS_PYTHON_QUALIFICATION_HOST
#define FIXTURE_DIAGNOSTIC(message) fputs(message "\n", stderr)
#else
#define FIXTURE_DIAGNOSTIC(message) ((void)0)
#endif

static int require_service(char requirement[64]) {
    const struct mach_header *header = _dyld_get_image_header(0);
    if (header == NULL || header->magic != MH_MAGIC_64) return 0;
    unsigned long size = 0;
    const uint8_t *pin = getsectiondata((const struct mach_header_64 *)header, "__TEXT",
                                       "__python_worker", &size);
    if (pin == NULL || size != 40) return 0;
    for (unsigned long i = 0; i < size; ++i)
        if (memchr("0123456789abcdef", pin[i], 16) == NULL) return 0;
    snprintf(requirement, 64, "cdhash H\"%.*s\"", (int)size, pin);
    return 1;
}

int mp_packaged(void) {
    char requirement[64];
    char image[PATH_MAX];
    uint32_t size = sizeof(image);
    if (!require_service(requirement) || _NSGetExecutablePath(image, &size) != 0) return 0;
    char *location = strrchr(image, '/');
    if (location == NULL) return 0;
    *location = '\0';
    const char suffix[] = "/Contents/MacOS";
    size_t length = strlen(image);
    if (length < sizeof(suffix) - 1 || strcmp(image + length - (sizeof(suffix) - 1), suffix) != 0)
        return 0;
    const char service[] = "/XPCServices/" SERVICE ".xpc/Contents/MacOS/service";
    size_t prefix = length - sizeof("/MacOS") + 1;
    if (prefix + sizeof(service) > sizeof(image)) return 0;
    memcpy(image + prefix, service, sizeof(service));
    struct stat status;
    return lstat(image, &status) == 0 && S_ISREG(status.st_mode);
}

static bool add_file(xpc_object_t files, const char *root, const char *relative, bool optional) {
    char path[PATH_MAX];
    if (snprintf(path, sizeof(path), "%s/%s", root, relative) >= (int)sizeof(path)) return false;
    int file = open(path, O_RDONLY | O_NONBLOCK | O_NOFOLLOW | O_CLOEXEC);
    if (file < 0) return optional && errno == ENOENT;
    off_t size;
    bool ok = py_regular_read(file, py_input_limit(relative), &size);
    if (ok) xpc_dictionary_set_fd(files, relative, file);
    close(file);
    return ok;
}

static bool add_tree(xpc_object_t files, const char *root, const char *directory) {
    char path[PATH_MAX];
    if (snprintf(path, sizeof(path), "%s/%s", root, directory) >= (int)sizeof(path)) return false;
    char *paths[] = {path, NULL};
    FTS *tree = fts_open(paths, FTS_NOCHDIR | FTS_PHYSICAL, NULL);
    if (tree == NULL) return false;
    size_t prefix = strlen(root) + 1;
    bool ok = true;
    for (;;) {
        errno = 0;
        FTSENT *entry = fts_read(tree);
        if (entry == NULL) { ok = errno == 0; break; }
        if (entry->fts_info == FTS_D || entry->fts_info == FTS_DP) continue;
        if (entry->fts_info != FTS_F || xpc_dictionary_get_count(files) >= PY_FILE_COUNT ||
            !add_file(files, root, entry->fts_path + prefix, false)) { ok = false; break; }
    }
    fts_close(tree);
    return ok;
}

static bool receive_file(const char *root, const char *relative, xpc_object_t value) {
    off_t limit = py_output_limit(relative);
    if (limit == 0 || xpc_get_type(value) != XPC_TYPE_FD) return false;
    int input = xpc_fd_dup(value);
    if (input < 0) return false;
    char path[PATH_MAX];
    off_t size;
    bool ok = false;
    if (py_regular_read(input, limit, &size) &&
        snprintf(path, sizeof(path), "%s/%s", root, relative) < (int)sizeof(path)) {
        int output = open(path, O_WRONLY | O_CREAT | O_TRUNC | O_NONBLOCK | O_NOFOLLOW | O_CLOEXEC, 0600);
        if (output >= 0) {
            off_t start = strcmp(relative, "outputs/worker.log") == 0 && size > PY_LOG_MAX ? size - PY_LOG_MAX : 0;
            ok = py_copy(input, output, start, size - start, -1);
            close(output);
        }
    }
    close(input);
    return ok;
}

struct mp_response {
    atomic_uint references;
    dispatch_semaphore_t ready;
    xpc_object_t value;
};

static void release_response(struct mp_response *response) {
    if (atomic_fetch_sub_explicit(&response->references, 1, memory_order_acq_rel) == 1) {
        if (response->value != NULL) xpc_release(response->value);
        dispatch_release(response->ready);
        free(response);
    }
}

static int receive_response(xpc_object_t response, const char *root) {
    if (xpc_get_type(response) != XPC_TYPE_DICTIONARY || xpc_dictionary_get_count(response) != 2) return -2;
    xpc_object_t status = xpc_dictionary_get_value(response, "status");
    xpc_object_t outputs = xpc_dictionary_get_value(response, "outputs");
    if (status == NULL || xpc_get_type(status) != XPC_TYPE_INT64 ||
        outputs == NULL || xpc_get_type(outputs) != XPC_TYPE_DICTIONARY) return -2;
    int64_t value = xpc_int64_get_value(status);
    if (value < 0 || value > 255 || !xpc_dictionary_apply(outputs, ^bool(const char *key, xpc_object_t file) {
        return (value == 0 || strcmp(key, "outputs/worker.log") == 0) && receive_file(root, key, file);
    })) return -2;
    return (int)value;
}

static int exchange(xpc_connection_t connection, const char *const *values, size_t count,
                    bool (*is_cancelled)(const void *), const void *context) {
    int cancel[2];
    if (pipe(cancel) != 0) return -1;
    if (fcntl(cancel[0], F_SETFD, FD_CLOEXEC) != 0 || fcntl(cancel[1], F_SETFD, FD_CLOEXEC) != 0) {
        close(cancel[0]); close(cancel[1]); return -1;
    }
    xpc_object_t message = xpc_dictionary_create(NULL, NULL, 0);
    xpc_object_t arguments = xpc_array_create(NULL, 0);
    for (size_t index = 1; index < count; ++index)
        xpc_array_set_string(arguments, XPC_ARRAY_APPEND, values[index]);
    xpc_dictionary_set_value(message, "arguments", arguments);
    xpc_release(arguments);
    xpc_object_t files = xpc_dictionary_create(NULL, NULL, 0);
    const char *root = values[0];
    bool assembled = add_tree(files, root, "skill") && add_tree(files, root, "inputs") &&
        add_file(files, root, "support/values.json", true) && add_file(files, root, "outputs/filled.pdf", true);
    if (assembled) {
        xpc_dictionary_set_value(message, "files", files);
        xpc_dictionary_set_fd(message, "cancel", cancel[0]);
    }
    xpc_release(files);
    close(cancel[0]);
    if (!assembled) {
        FIXTURE_DIAGNOSTIC("Could not assemble qualification input descriptors");
        close(cancel[1]); xpc_release(message); return -2;
    }

    struct mp_response *response = calloc(1, sizeof(*response));
    if (response == NULL || (response->ready = dispatch_semaphore_create(0)) == NULL) {
        free(response); close(cancel[1]); xpc_release(message); return -1;
    }
    atomic_init(&response->references, 2);
    xpc_connection_send_message_with_reply(connection, message, NULL, ^(xpc_object_t reply) {
        response->value = xpc_retain(reply);
        dispatch_semaphore_signal(response->ready);
        release_response(response);
    });
    xpc_release(message);

    int result = -2;
    bool cancelled = false;
    uint64_t deadline = clock_gettime_nsec_np(CLOCK_UPTIME_RAW) + 25 * NSEC_PER_SEC;
    while (clock_gettime_nsec_np(CLOCK_UPTIME_RAW) < deadline) {
        if (!cancelled && is_cancelled(context)) {
            cancelled = true;
            close(cancel[1]);
        }
        if (dispatch_semaphore_wait(response->ready, dispatch_time(DISPATCH_TIME_NOW, 25 * NSEC_PER_MSEC)) == 0) {
            // An XPC error is not evidence the service reaped the child.
            if (xpc_get_type(response->value) == XPC_TYPE_DICTIONARY) {
                result = cancelled || is_cancelled(context) ? -3 : receive_response(response->value, root);
                if (result == -2) FIXTURE_DIAGNOSTIC("The qualification worker returned an invalid file receipt");
            } else {
                FIXTURE_DIAGNOSTIC("The qualification XPC connection ended before delivering a reply");
            }
            break;
        }
    }
    // Closing the write end also cancels a run if the request times out.
    if (!cancelled) close(cancel[1]);
    release_response(response);
    return result;
}

int mp_connect_run(const char *service, const char *requirement,
                   const char *const *values, size_t count,
                   bool (*is_cancelled)(const void *), const void *context) {
    if (count < 3 || count > 67) return -1;
    if (is_cancelled(context)) return -3;
    xpc_connection_t connection = xpc_connection_create(service, NULL);
    if (connection == NULL) return -1;
    if (xpc_connection_set_peer_code_signing_requirement(connection, requirement) != 0) {
        xpc_release(connection);
        return -1;
    }
    xpc_connection_set_event_handler(connection, ^(xpc_object_t event) { (void)event; });
    xpc_connection_resume(connection);
    int result = exchange(connection, values, count, is_cancelled, context);
    xpc_connection_cancel(connection);
    xpc_release(connection);
    return result;
}

int mp_run(const char *const *values, size_t count,
           bool (*is_cancelled)(const void *), const void *context) {
    char requirement[64];
    if (!require_service(requirement)) return -1;
    return mp_connect_run(SERVICE, requirement, values, count, is_cancelled, context);
}
