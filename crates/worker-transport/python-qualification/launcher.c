// SPDX-License-Identifier: Apache-2.0
// Install the isolated Python policy before the interpreter can see user data.
#include <errno.h>
#include <CommonCrypto/CommonDigest.h>
#include <fcntl.h>
#include <limits.h>
#include <pwd.h>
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
    "(allow process-exec (literal (param \"IMAGE\")) (literal (param \"FRAMEWORK\")))\n"
    "(allow sysctl-read)\n(allow file-read-metadata)\n"
    "(allow process-info* (target self))\n"
    "(allow signal (target self))\n"
    "(allow file-read-data (literal \"/\") (literal \"/dev/null\") (literal \"/dev/urandom\")"
    " (subpath \"/System/Library\") (subpath \"/usr/lib\")"
    " (subpath (param \"RUNTIME\")) (subpath (param \"ENV\"))"
    " (subpath (param \"SCRATCH\")) (subpath (param \"ADAPTER\")))\n"
    "(allow file-map-executable (subpath \"/System/Library\") (subpath \"/usr/lib\")"
    " (subpath (param \"RUNTIME\")) (subpath (param \"ENV\")))\n"
    // The approved workflow has twelve file slots. RLIMIT_FSIZE bounds each;
    // none of the directories or supervisor-owned files is writable here.
    "(allow file-write*"
    " (literal (param \"FIELDS\")) (literal (param \"ARTIFACT\"))"
    " (literal (param \"ORIGINAL1\")) (literal (param \"ORIGINAL2\"))"
    " (literal (param \"ORIGINAL3\")) (literal (param \"ORIGINAL4\"))"
    " (literal (param \"FILLED1\")) (literal (param \"FILLED2\"))"
    " (literal (param \"FILLED3\")) (literal (param \"FILLED4\"))"
    " (literal (param \"RESULT\")) (literal (param \"STARTED\")))\n";

// Keep Python's isolated startup. Add only the selected script's bundled
// directory to its import path after startup so published sibling imports work.
static const char bootstrap[] =
    "import os,runpy,sys\n"
    "from importlib.metadata import PackageNotFoundError,version\n"
    "try:\n"
    "    if sys.version_info[:3] != (3,11,12) or any(version(name) != expected for name,expected in "
    "(('pypdf','7.4.0'),('pdf2image','1.17.1'),('Pillow','13.0.0'))):\n"
    "        raise SystemExit(78)\n"
    "    import pypdf,pdf2image,PIL.Image\n"
    "except (ImportError,PackageNotFoundError,OSError):\n"
    "    raise SystemExit(78)\n"
    "if sys.argv[1] == 'render':\n"
    "    sys.path.insert(0,sys.argv[2])\n"
    "    import minutus_pdf_adapter\n"
    "    sys.path.pop(0)\n"
    "    minutus_pdf_adapter.install(sys.argv[4])\n"
    "sys.argv=sys.argv[3:]\n"
    "sys.path.insert(0,os.path.dirname(os.path.abspath(sys.argv[0])))\n"
    "try:\n"
    "    runpy.run_path(sys.argv[0],run_name='__main__')\n"
    "except ModuleNotFoundError as error:\n"
    "    name=error.name\n"
    "    if isinstance(name,str) and 1 <= len(name) <= 128 and name.isascii() and all(part.isidentifier() for part in name.split('.')):\n"
    "        print('MINUTUS_MISSING_MODULE='+name,file=sys.stderr)\n"
    "    raise SystemExit(79) from None\n";

static int approved_runtime(void) {
    const struct { const char *path; const char *digest; } files[] = PYTHON_TOOLCHAIN_FILES;
    for (size_t index = 0; index < sizeof(files) / sizeof(*files); ++index) {
        int file = open(files[index].path, O_RDONLY | O_NOFOLLOW | O_CLOEXEC);
        if (file < 0) return 0;
        struct stat metadata;
        if (fstat(file, &metadata) != 0 || !S_ISREG(metadata.st_mode) || metadata.st_size <= 0 ||
            metadata.st_size > 128 * 1024 * 1024) { close(file); return 0; }
        CC_SHA256_CTX hash;
        unsigned char buffer[32768], bytes[CC_SHA256_DIGEST_LENGTH];
        char digest[CC_SHA256_DIGEST_LENGTH * 2 + 1];
        ssize_t count;
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
        CC_SHA256_Init(&hash);
        while ((count = read(file, buffer, sizeof(buffer))) > 0) CC_SHA256_Update(&hash, buffer, (CC_LONG)count);
        CC_SHA256_Final(bytes, &hash);
#pragma clang diagnostic pop
        close(file);
        if (count < 0) return 0;
        for (size_t byte = 0; byte < sizeof(bytes); ++byte) snprintf(digest + 2 * byte, 3, "%02x", bytes[byte]);
        if (strcmp(digest, files[index].digest) != 0) return 0;
    }
    return 1;
}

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

static int staged_pdf_path(const char *scratch, const char *path) {
    char canonical[PATH_MAX], expected[PATH_MAX];
    struct stat information;
    return (strncmp(path, "inputs/", 7) == 0 || strncmp(path, "outputs/", 8) == 0) &&
           snprintf(expected, sizeof(expected), "%s/%s", scratch, path) < (int)sizeof(expected) &&
           realpath(path, canonical) != NULL && strcmp(expected, canonical) == 0 &&
           lstat(path, &information) == 0 && S_ISREG(information.st_mode) && information.st_nlink == 1;
}

static int seal(const char *scratch, const char *outputs, const char *adapter,
                const char *image, const char *framework, const char *environment) {
    const char *slots[][2] = {
        {"FIELDS", "fields.json"}, {"ARTIFACT", "filled.pdf"},
        {"ORIGINAL1", "original/page_1.png"}, {"ORIGINAL2", "original/page_2.png"},
        {"ORIGINAL3", "original/page_3.png"}, {"ORIGINAL4", "original/page_4.png"},
        {"FILLED1", "filled/page_1.png"}, {"FILLED2", "filled/page_2.png"},
        {"FILLED3", "filled/page_3.png"}, {"FILLED4", "filled/page_4.png"},
        {"RESULT", "result"}, {"STARTED", "started"},
    };
    const size_t count = sizeof(slots) / sizeof(*slots);
    char paths[sizeof(slots) / sizeof(*slots)][PATH_MAX];
    const char *parameters[37] = {"RUNTIME", PYTHON_RUNTIME, "ENV", environment,
                                  "SCRATCH", scratch, "ADAPTER", adapter,
                                  "IMAGE", image, "FRAMEWORK", framework};
    for (size_t index = 0; index < count; ++index) {
        if (snprintf(paths[index], sizeof(paths[index]), "%s/%s", outputs, slots[index][1]) >= PATH_MAX)
            return 0;
        parameters[12 + 2 * index] = slots[index][0];
        parameters[13 + 2 * index] = paths[index];
    }
    char *error = NULL;
    int result = sandbox_init_with_parameters(policy, 0, parameters, &error);
    if (error != NULL) sandbox_free_error(error);
    return result == 0;
}

static int python_environment(char environment[PATH_MAX], char executable[PATH_MAX]) {
#ifdef PYTHON_HOME_VENV
    struct passwd user, *entry = NULL;
    char buffer[16384], home[PATH_MAX], canonical[PATH_MAX];
    if (getpwuid_r(geteuid(), &user, buffer, sizeof(buffer), &entry) != 0 || entry == NULL ||
        user.pw_dir == NULL || realpath(user.pw_dir, home) == NULL ||
        snprintf(environment, PATH_MAX, "%s/%s", home, PYTHON_HOME_VENV) >= PATH_MAX ||
        realpath(environment, canonical) == NULL || strcmp(environment, canonical) != 0 ||
        snprintf(executable, PATH_MAX, "%s/bin/python", environment) >= PATH_MAX ||
        realpath(executable, canonical) == NULL || strcmp(canonical, PYTHON_SHIM) != 0) return 0;
#else
    if (strlcpy(environment, PYTHON_ENV, PATH_MAX) >= PATH_MAX ||
        strlcpy(executable, PYTHON_EXECUTABLE, PATH_MAX) >= PATH_MAX) return 0;
#endif
    return 1;
}

int main(int argc, char **argv) {
    char outputs[PATH_MAX], python_env[PATH_MAX], python[PATH_MAX];
    if (argc < 3 || argc > 69 || geteuid() == 0) return 64;
    if (!private_scratch(argv[1], outputs)) return 65;
    if (!limits()) return 67;
    if (!approved_runtime()) return 78;
    char *environment[] = {"LC_ALL=C", NULL};
    if (strcmp(argv[2], "pdfinfo") == 0 || strcmp(argv[2], "ppm") == 0) {
        if (argc != 4 || !staged_pdf_path(argv[1], argv[3])) return 66;
        char *info[] = {PYTHON_POPPLER_INFO, argv[3], NULL};
        char *ppm[] = {PYTHON_POPPLER_PPM, "-r", "200", argv[3], "-f", "1", "-l", "4", NULL};
        char **command = strcmp(argv[2], "pdfinfo") == 0 ? info : ppm;
        if (!seal(argv[1], "/dev/null", "/dev/null", command[0], "/dev/null", "/dev/null")) return 70;
        execve(command[0], command, environment);
        return errno == ENOENT ? 78 : 71;
    }
    if (argc < 5 || (strcmp(argv[2], "python") != 0 && strcmp(argv[2], "render") != 0) ||
        !bundled_script(argv[1], argv[4])) return 66;
    if (!python_environment(python_env, python)) return 78;
    if (!seal(argv[1], outputs, argv[3], PYTHON_SHIM, PYTHON_FRAMEWORK, python_env)) return 70;
    char *python_arguments[72] = {python, "-IB", "-c", (char *)bootstrap};
    for (int index = 2; index < argc; ++index) python_arguments[index + 2] = argv[index];
    execve(python, python_arguments, environment);
    return errno == ENOENT ? 78 : 71;
}
