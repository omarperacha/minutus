// Private descriptor worker. The upstream inference engine runs in process;
// this executable never starts an HTTP listener.
#include "common.h"
#include "ggml-backend.h"
#include "server-context.h"

#include <array>
#include <cerrno>
#include <charconv>
#include <csignal>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <fcntl.h>
#include <stdexcept>
#include <string_view>
#include <sys/event.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <thread>
#include <unistd.h>

namespace {
constexpr char protocol[] = "GLM1";
constexpr size_t max_request = 40 * 1024 * 1024;
constexpr size_t max_response = 256 * 1024;
constexpr uint32_t max_context = 32768;
constexpr uint32_t max_output = 4096;
int protocol_output = -1;

bool read_exact(void *buffer, size_t size, bool allow_eof = false) {
    auto *bytes = static_cast<unsigned char *>(buffer);
    const auto *begin = bytes;
    while (size != 0) {
        const auto count = read(STDIN_FILENO, bytes, size);
        if (count < 0 && errno == EINTR) {
            continue;
        }
        if (!count && allow_eof && bytes == begin) {
            return false;
        }
        if (count <= 0) {
            throw std::runtime_error("incomplete worker request");
        }
        bytes += count;
        size -= static_cast<size_t>(count);
    }
    return true;
}

void write_exact(const void *buffer, size_t size) {
    auto *bytes = static_cast<const unsigned char *>(buffer);
    while (size != 0) {
        const auto count = write(protocol_output, bytes, size);
        if (count < 0 && errno == EINTR) {
            continue;
        }
        if (count <= 0) {
            throw std::runtime_error("closed worker channel");
        }
        bytes += count;
        size -= static_cast<size_t>(count);
    }
}

void emit(const json &event) {
    const auto bytes = event.dump();
    if (bytes.size() > max_response) {
        throw std::runtime_error("oversized worker response");
    }
    const auto len = static_cast<uint32_t>(bytes.size());
    write_exact(&len, sizeof len);
    write_exact(bytes.data(), bytes.size());
}

class Files {
public:
    Files() = default;
    Files(const Files &) = delete;
    Files & operator=(const Files &) = delete;
    ~Files() {
        for (auto fd : descriptors) {
            if (fd >= 0) {
                close(fd);
            }
        }
    }

    void receive(size_t expected) {
        std::array<char, 4> marker{};
        iovec bytes{marker.data(), marker.size()};
        alignas(cmsghdr) char control[CMSG_SPACE(sizeof(int) * 3)]{};
        msghdr message{};
        message.msg_iov = &bytes;
        message.msg_iovlen = 1;
        message.msg_control = control;
        message.msg_controllen = sizeof control;
        ssize_t count;
        do {
            count = recvmsg(STDIN_FILENO, &message, MSG_WAITALL);
        } while (count < 0 && errno == EINTR);
        const auto *rights = CMSG_FIRSTHDR(&message);
        if (count != 4 || std::string_view(marker.data(), marker.size()) != protocol
            || (message.msg_flags & (MSG_TRUNC | MSG_CTRUNC)) || !rights
            || rights->cmsg_level != SOL_SOCKET || rights->cmsg_type != SCM_RIGHTS
            || rights->cmsg_len != CMSG_LEN(expected * sizeof(int))
            || CMSG_NXTHDR(&message, const_cast<cmsghdr *>(rights))) {
            throw std::runtime_error("invalid Glimmer descriptor handshake");
        }
        std::memcpy(descriptors.data(), CMSG_DATA(rights), expected * sizeof(int));
        for (size_t index = 0; index < expected; ++index) {
            const auto fd = descriptors[index];
            const auto flags = fcntl(fd, F_GETFL);
            struct stat info{};
            if (fd <= STDERR_FILENO || flags == -1 || (flags & O_ACCMODE) != O_RDONLY
                || fstat(fd, &info) || !S_ISREG(info.st_mode) || fcntl(fd, F_SETFD, FD_CLOEXEC)
                || lseek(fd, 0, SEEK_SET)) {
                throw std::runtime_error("invalid Glimmer model descriptor");
            }
        }
    }

    std::string path(size_t index) const {
        return "/dev/fd/" + std::to_string(descriptors.at(index));
    }

private:
    std::array<int, 3> descriptors{-1, -1, -1};
};

void watch_host() {
    const auto queue = kqueue();
    struct kevent event{};
    EV_SET(&event, STDIN_FILENO, EVFILT_READ, EV_ADD | EV_CLEAR, 0, 0, nullptr);
    if (queue < 0 || kevent(queue, &event, 1, nullptr, 0, nullptr)) {
        std::_Exit(1);
    }
    for (;;) {
        const auto result = kevent(queue, nullptr, 0, &event, 1, nullptr);
        if (result < 0 && errno == EINTR) {
            continue;
        }
        if (result != 1 || (event.flags & EV_ERROR)) {
            std::_Exit(1);
        }
        if (event.flags & EV_EOF) {
            std::_Exit(0);
        }
    }
}

void forward_sse(const std::string &bytes) {
    const std::string_view view(bytes);
    size_t start = 0;
    while (start < view.size()) {
        const auto end = view.find('\n', start);
        const auto line = view.substr(start, end == std::string_view::npos ? end : end - start);
        constexpr std::string_view prefix = "data: ";
        if (line.substr(0, prefix.size()) == prefix && line.substr(prefix.size()) != "[DONE]") {
            emit({{"chunk", json::parse(std::string(line.substr(prefix.size())))}});
        }
        if (end == std::string_view::npos) {
            break;
        }
        start = end + 1;
    }
}

void serve(server_routes &routes, uint32_t capacity) {
    const std::function<bool()> should_stop = [] { return false; };
    uint32_t length = 0;
    while (read_exact(&length, sizeof length, true)) {
        if (!length || length > max_request) {
            throw std::runtime_error("invalid Glimmer request size");
        }
        std::string body(length, '\0');
        read_exact(body.data(), length);
        auto request = json::parse(body);
        const auto operation = request.at("op").get<std::string>();
        auto chat = request.at("chat");
        const auto limit = chat.at("max_tokens").get<uint32_t>();
        if (!limit || limit > max_output || limit >= capacity
            || (operation != "count" && operation != "chat")) {
            throw std::runtime_error("invalid Glimmer admission");
        }
        chat["cache_prompt"] = operation == "chat" && request.at("reuse_prefix").get<bool>();
        chat["stream"] = true;
        chat["stream_options"] = {{"include_usage", true}};
        chat["n"] = 1;
        chat["timings_per_token"] = true;
        server_http_req native{{}, {}, "", "", chat.dump(), {}, should_stop};
        auto counted = routes.post_chat_completions_tok(native);
        if (counted->status != 200) {
            throw std::runtime_error("Glimmer native count failed");
        }
        auto counts = json::parse(counted->data);
        const auto tokens = counts.at("input_tokens").get<uint32_t>();
        const auto positions = counts.at("input_positions").get<uint32_t>();
        if (!tokens || !positions || std::max(tokens, positions) > capacity - limit) {
            emit({{"rejected", true}});
            continue;
        }
        emit({{"tokens", tokens}, {"positions", positions}});
        if (operation == "count") {
            continue;
        }
        auto response = routes.post_chat_completions(native);
        if (response->status != 200 || !response->is_stream()) {
            throw std::runtime_error("Glimmer generation failed");
        }
        bool more = true;
        while (more) {
            std::string output;
            more = response->next(output);
            forward_sse(output);
        }
        response->on_complete();
        emit({{"end", true}});
    }
}
} // namespace

int main(int argc, char **argv) {
    try {
        if (argc == 2 && std::string_view(argv[1]) == "--protocol-version") {
            std::puts("2");
            return 0;
        }
        if (argc != 3 && argc != 4) {
            return 1;
        }
        const bool draft = argc == 4 && std::string_view(argv[3]) == "--draft";
        if (std::string_view(argv[1]) != "--context" || (argc == 4 && !draft)) {
            return 1;
        }
        uint32_t context = 0;
        const auto *end = argv[2] + std::strlen(argv[2]);
        const auto parsed = std::from_chars(argv[2], end, context);
        if (parsed.ec != std::errc{} || parsed.ptr != end || context < 4096 || context > max_context) {
            return 1;
        }
        Files files;
        files.receive(draft ? 3 : 2);
        std::thread(watch_host).detach();
        protocol_output = dup(STDOUT_FILENO);
        if (protocol_output < 0 || dup2(STDERR_FILENO, STDOUT_FILENO) < 0) {
            return 1;
        }
        common_init();
        llama_backend_init();
        auto *metal = ggml_backend_dev_by_name("MTL0");
        if (!metal) {
            return 1;
        }
        common_params params;
        params.model.path = files.path(0);
        params.mmproj.path = files.path(1);
        params.devices = {metal, nullptr};
        params.mmproj_device = metal;
        params.n_gpu_layers = 999;
        params.n_ctx = context;
        params.n_parallel = 1;
        params.cpuparams.n_threads = 8;
        params.cpuparams_batch.n_threads = 8;
        params.speculative.draft.cpuparams.n_threads = 8;
        params.speculative.draft.cpuparams_batch.n_threads = 8;
        params.warmup = false;
        params.fit_params = false;
        params.chat_input_special = false;
        params.image_max_tokens = 4096;
        params.flash_attn_type = LLAMA_FLASH_ATTN_TYPE_ENABLED;
        params.ctx_shift = false;
        // Retain only the live slot. Never save whole prompts in the server's RAM cache.
        params.cache_ram_mib = 0;
        if (draft) {
            params.speculative.types = {COMMON_SPECULATIVE_TYPE_DRAFT_DFLASH2};
            params.speculative.draft.mparams.path = files.path(2);
            params.speculative.draft.n_max = 15;
            params.speculative.draft.n_gpu_layers = 999;
            params.speculative.draft.devices = {metal, nullptr};
        }
        server_context engine;
        if (!engine.load_model(params) || !engine.get_meta().has_inp_image || engine.draft_active() != draft) {
            return 1;
        }
        server_routes routes(params, engine);
        routes.update_meta(engine);
        routes.init_routes();
        std::thread evaluation([&engine] { engine.start_loop(); });
        try {
            emit({{"ready", context}, {"draft", draft}, {"protocol", 2}});
            serve(routes, context);
        } catch (...) {
            engine.terminate();
            evaluation.join();
            throw;
        }
        engine.terminate();
        evaluation.join();
        return 0;
    } catch (const std::exception &error) {
        std::fprintf(stderr, "%s\n", error.what());
        return 1;
    }
}
