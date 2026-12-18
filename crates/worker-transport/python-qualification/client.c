// SPDX-License-Identifier: Apache-2.0
// Native packaged Python client. The service identity is pinned in the host image.
#include <dispatch/dispatch.h>
#include <fcntl.h>
#include <limits.h>
#include <mach-o/dyld.h>
#include <mach-o/getsect.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>
#include <xpc/xpc.h>

#define SERVICE "ai.minutus.worker.python"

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

static void cancel_at(int support) {
    int marker = openat(support, "cancel", O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
    if (marker >= 0) close(marker);
}

int mp_run(const char *const *values, size_t count, int support,
           bool (*is_cancelled)(const void *), const void *context) {
    char requirement[64];
    if (!require_service(requirement) || count < 3 || count > 67) return -1;
    if (is_cancelled(context)) return -3;
    xpc_connection_t connection = xpc_connection_create(SERVICE, NULL);
    if (connection == NULL) return -1;
    if (xpc_connection_set_peer_code_signing_requirement(connection, requirement) != 0) {
        xpc_release(connection);
        return -1;
    }
    dispatch_semaphore_t ready = dispatch_semaphore_create(0);
    if (ready == NULL) { xpc_release(connection); return -1; }
    xpc_connection_set_event_handler(connection, ^(xpc_object_t event) { (void)event; });
    xpc_connection_resume(connection);
    xpc_object_t message = xpc_dictionary_create(NULL, NULL, 0);
    xpc_object_t arguments = xpc_array_create(NULL, 0);
    for (size_t index = 0; index < count; ++index)
        xpc_array_set_string(arguments, XPC_ARRAY_APPEND, values[index]);
    xpc_dictionary_set_value(message, "arguments", arguments);
    xpc_release(arguments);

    __block int exit_status = -2;
    dispatch_retain(ready);
    xpc_connection_send_message_with_reply(connection, message, NULL, ^(xpc_object_t reply) {
        if (xpc_get_type(reply) == XPC_TYPE_DICTIONARY && xpc_dictionary_get_count(reply) == 1) {
            xpc_object_t status = xpc_dictionary_get_value(reply, "status");
            if (status != NULL && xpc_get_type(status) == XPC_TYPE_INT64) {
                int64_t value = xpc_int64_get_value(status);
                if (value >= 0 && value <= 255) exit_status = (int)value;
            }
        }
        dispatch_semaphore_signal(ready);
        dispatch_release(ready);
    });
    xpc_release(message);

    int result = -2;
    bool cancelled = false;
    uint64_t deadline = clock_gettime_nsec_np(CLOCK_UPTIME_RAW) + 25 * NSEC_PER_SEC;
    while (clock_gettime_nsec_np(CLOCK_UPTIME_RAW) < deadline) {
        if (!cancelled && is_cancelled(context)) {
            cancelled = true;
            cancel_at(support);
        }
        if (dispatch_semaphore_wait(ready, dispatch_time(DISPATCH_TIME_NOW, 25 * NSEC_PER_MSEC)) == 0) {
            result = cancelled && exit_status >= 0 ? -3 : exit_status;
            break;
        }
    }
    if (result == -2) cancel_at(support);
    xpc_connection_cancel(connection);
    xpc_release(connection);
    dispatch_release(ready);
    return result;
}
