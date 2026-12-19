// SPDX-License-Identifier: Apache-2.0
// The Python service exchanges bounded regular files by descriptor. It never
// opens a caller's scratch directory or receives any project path.
#ifndef MINUTUS_PYTHON_FILES_H
#define MINUTUS_PYTHON_FILES_H

#include <errno.h>
#include <fcntl.h>
#include <poll.h>
#include <stdbool.h>
#include <stdint.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#define PY_MIB (1024 * 1024)
#define PY_FILE_COUNT 522
#define PY_INPUT_TOTAL (65 * PY_MIB)
#define PY_LOG_MAX (16 * 1024)

static const char *const py_outputs[] = {
    "outputs/result", "outputs/fields.json", "outputs/filled.pdf",
    "outputs/original/page_1.png", "outputs/original/page_2.png",
    "outputs/original/page_3.png", "outputs/original/page_4.png",
    "outputs/filled/page_1.png", "outputs/filled/page_2.png",
    "outputs/filled/page_3.png", "outputs/filled/page_4.png", "outputs/worker.log",
};

static inline bool py_cancelled(int fd) {
    struct pollfd event = {.fd = fd, .events = POLLIN};
    int status;
    do { status = poll(&event, 1, 0); } while (status < 0 && errno == EINTR);
    return status != 0;
}

static inline off_t py_input_limit(const char *path) {
    if (strncmp(path, "skill/", 6) == 0) {
        if (strlen(path) > 1030) return 0;
        const char *start = path + 6;
        size_t depth = 0;
        for (const char *cursor = start;; ++cursor) {
            unsigned char byte = (unsigned char)*cursor;
            if (byte == '/' || byte == '\0') {
                size_t len = (size_t)(cursor - start);
                if (++depth > 8 || len == 0 || (len == 1 && start[0] == '.') ||
                    (len == 2 && start[0] == '.' && start[1] == '.')) return 0;
                if (byte == '\0') return 8 * PY_MIB;
                start = cursor + 1;
            } else if (byte < 32 || byte == 127 || byte == '\\' || byte == ':') {
                return 0;
            }
        }
    }
    if (strncmp(path, "inputs/", 7) == 0 && path[7] >= '1' && path[7] <= '8' && path[8] == '\0')
        return 16 * PY_MIB;
    if (strcmp(path, "support/values.json") == 0) return 32 * 1024;
    if (strcmp(path, "outputs/filled.pdf") == 0) return 16 * PY_MIB;
    return 0;
}

static inline off_t py_output_limit(const char *path) {
    if (strcmp(path, "outputs/worker.log") == 0) return 16 * PY_MIB;
    if (strcmp(path, "outputs/result") == 0) return PY_MIB;
    for (size_t index = 0; index < sizeof(py_outputs) / sizeof(*py_outputs); ++index)
        if (strcmp(path, py_outputs[index]) == 0) return 16 * PY_MIB;
    return 0;
}

static inline bool py_regular_read(int fd, off_t limit, off_t *size) {
    struct stat st;
    int flags = fcntl(fd, F_GETFL);
    if (limit <= 0 || flags < 0 || (flags & O_ACCMODE) != O_RDONLY ||
        fstat(fd, &st) != 0 || !S_ISREG(st.st_mode) || st.st_size < 0 || st.st_size > limit)
        return false;
    *size = st.st_size;
    return true;
}

static inline bool py_copy(int from, int to, off_t start, off_t size, int cancel) {
    char buffer[16384];
    off_t copied = 0;
    while (copied < size) {
        if (cancel >= 0 && py_cancelled(cancel)) return false;
        size_t chunk = (size - copied < (off_t)sizeof(buffer)) ? (size_t)(size - copied) : sizeof(buffer);
        ssize_t n = pread(from, buffer, chunk, start + copied);
        if (n < 0 && errno == EINTR) continue;
        if (n <= 0) return false;
        for (ssize_t written = 0; written < n;) {
            ssize_t step = write(to, buffer + written, (size_t)(n - written));
            if (step < 0 && errno == EINTR) continue;
            if (step <= 0) return false;
            written += step;
        }
        copied += n;
    }
    return true;
}

#endif
