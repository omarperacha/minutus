#include <cstdio>
#include <cstring>

extern "C" FILE * darwin_fopen(const char *, const char *) __asm("_fopen$DARWIN_EXTSN");

namespace {

void trace(const char * path, const char * mode) {
    if (std::strstr(path, ".gguf") != nullptr) {
        std::fprintf(stderr, "QW4_OPEN\t%s\t%s\n", mode, path);
    }
}

FILE * trace_fopen(const char * path, const char * mode) {
    trace(path, mode);
    return std::fopen(path, mode);
}

FILE * trace_darwin_fopen(const char * path, const char * mode) {
    trace(path, mode);
    return darwin_fopen(path, mode);
}

// Loaded only into the standalone probe. The legacy decoy test establishes
// that the interposer observes the GGUF loader's open attempts. The C library
// uses the Darwin extension symbol while C++ can bind the plain symbol.
__attribute__((used, section("__DATA,__interpose")))
const struct {
    decltype(&std::fopen) replacement;
    decltype(&std::fopen) original;
} audit[] = {{trace_fopen, std::fopen}, {trace_darwin_fopen, darwin_fopen}};

} // namespace
