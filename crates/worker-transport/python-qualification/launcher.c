// SPDX-License-Identifier: Apache-2.0
// Install the isolated Python policy before the interpreter can see user data.
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <unistd.h>

#include "python_toolchain.h"

extern int sandbox_init_with_parameters(const char *, unsigned long long,
                                       const char *const[], char **);
extern void sandbox_free_error(char *);

static const char policy[] =
    "(version 1)\n(deny default)\n"
    PYTHON_NATIVE_POLICY
    "(allow process-fork)\n"
    "(allow sysctl-read)\n(allow file-read-metadata)\n"
    "(allow process-info* (target self) (target children))\n"
    "(allow signal (target self) (target children))\n"
    "(allow file-read-data (literal \"/\") (literal \"/dev/null\") (literal \"/dev/urandom\")"
    " (subpath \"/System/Library\") (subpath \"/usr/lib\")"
    " (subpath (param \"RUNTIME\")) (subpath (param \"ENV\"))"
    " (subpath (param \"SCRATCH\")))\n"
    "(allow file-map-executable (subpath \"/System/Library\") (subpath \"/usr/lib\")"
    " (subpath (param \"RUNTIME\")) (subpath (param \"ENV\")))\n"
    "(allow file-write* (subpath (param \"OUTPUTS\")))\n";

// Keep Python's isolated startup. Add only the selected script's bundled
// directory to its import path after startup so published sibling imports work.
static const char bootstrap[] =
    "import os,runpy,sys\n"
    "sys.argv=sys.argv[1:]\n"
    "sys.path.insert(0,os.path.dirname(os.path.abspath(sys.argv[0])))\n"
    "runpy.run_path(sys.argv[0],run_name='__main__')\n";

static int private_scratch(const char *path, char outputs[PATH_MAX]) {
    struct stat status;
    char normalized[PATH_MAX];
    if (realpath(path, normalized) == NULL || strcmp(path, normalized) != 0 ||
        lstat(path, &status) != 0 || !S_ISDIR(status.st_mode) || status.st_uid != geteuid() ||
        (status.st_mode & 077) != 0 ||
        snprintf(outputs, PATH_MAX, "%s/outputs", path) >= PATH_MAX ||
        lstat(outputs, &status) != 0 || !S_ISDIR(status.st_mode)) return 0;
    return chdir(path) == 0;
}

static int limits(void) {
    const struct rlimit file = {16 * 1024 * 1024, 16 * 1024 * 1024};
    const struct rlimit files = {64, 64}, core = {0, 0}, cpu = {15, 15};
    return setrlimit(RLIMIT_FSIZE, &file) == 0 && setrlimit(RLIMIT_NOFILE, &files) == 0 &&
           setrlimit(RLIMIT_CORE, &core) == 0 && setrlimit(RLIMIT_CPU, &cpu) == 0;
}

static int bundled_script(const char *scratch, const char *path) {
    char canonical[PATH_MAX], expected[PATH_MAX];
    return strncmp(path, "skill/scripts/", sizeof("skill/scripts/") - 1) == 0 &&
           snprintf(expected, sizeof(expected), "%s/%s", scratch, path) < (int)sizeof(expected) &&
           realpath(path, canonical) != NULL && strcmp(expected, canonical) == 0;
}

int main(int argc, char **argv) {
    char outputs[PATH_MAX];
    if (argc < 3 || argc > 67 || geteuid() == 0) return 64;
    if (!private_scratch(argv[1], outputs)) return 65;
    if (!bundled_script(argv[1], argv[2])) return 66;
    if (!limits()) return 67;

    const char *parameters[] = {"RUNTIME", PYTHON_RUNTIME, "ENV", PYTHON_ENV,
                                "SCRATCH", argv[1], "OUTPUTS", outputs, NULL};
    char *error = NULL;
    if (sandbox_init_with_parameters(policy, 0, parameters, &error) != 0) {
        if (error != NULL) sandbox_free_error(error);
        return 70;
    }
    char *python_arguments[70] = {PYTHON_EXECUTABLE, "-IB", "-c", (char *)bootstrap};
    for (int index = 2; index < argc; ++index) python_arguments[index + 2] = argv[index];
    char *environment[] = {"PATH=" PYTHON_POPPLER_BIN, "LC_ALL=C", NULL};
    execve(PYTHON_EXECUTABLE, python_arguments, environment);
    return errno == ENOENT ? 78 : 71;
}
