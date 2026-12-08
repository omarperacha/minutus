// This worker uses four read-only descriptors and its inherited request channel.
#include "admission.h"
#include "transport.h"
#include "llama.h"
#include "mtmd.h"
#include "ggml-backend.h"

#include <algorithm>
#include <cstdio>
#include <memory>
#include <stdexcept>
#include <string_view>
#include <thread>
#include <vector>

namespace {
using namespace qw4;

constexpr uint32_t batch_tokens = 256;
using Model = std::unique_ptr<llama_model, decltype(&llama_model_free)>;
using Context = std::unique_ptr<llama_context, decltype(&llama_free)>;
using Projector = std::unique_ptr<mtmd_context, decltype(&mtmd_free)>;
using Batch = std::unique_ptr<llama_batch_ext, decltype(&llama_batch_ext_free)>;
using Sampler = std::unique_ptr<llama_sampler, decltype(&llama_sampler_free)>;

Model load_model(const ModelFiles & files, ggml_backend_dev_t * devices, bool vocab_only = false) {
    const std::array<std::string, 3> names{files.path(0), files.path(1), files.path(2)};
    const char * paths[]{names[0].c_str(), names[1].c_str(), names[2].c_str()};
    auto parameters = llama_model_default_params();
    parameters.devices = devices;
    parameters.n_gpu_layers = -1;
    parameters.strict_splits = true;
    parameters.vocab_only = vocab_only;
    parameters.load_mode = LLAMA_LOAD_MODE_MMAP;
    parameters.lazy_mode = LLAMA_LAZY_MODE_AUTO;
    return {llama_model_load_from_splits(paths, 3, parameters), llama_model_free};
}

void evaluate(llama_context * context, const llama_token * tokens, uint32_t count, llama_pos position,
              bool output) {
    Batch batch(llama_batch_ext_init(context), llama_batch_ext_free);
    if (!batch) {
        throw std::runtime_error("cannot allocate native batch");
    }
    for (uint32_t index = 0; index < count; ++index) {
        const auto row = llama_batch_ext_add_token(batch.get(), 0, tokens[index]);
        const llama_pos pos = position + static_cast<llama_pos>(index);
        if (row != static_cast<int32_t>(index) || !llama_batch_ext_set_pos(batch.get(), row, &pos)
            || !llama_batch_ext_set_output_logits(batch.get(), row, output && index + 1 == count)) {
            throw std::runtime_error("invalid native batch");
        }
    }
    if (llama_process(context, LLAMA_PROCESS_TYPE_DECODE, batch.get()) != 0) {
        throw std::runtime_error("native evaluation failed");
    }
}

llama_pos prefill_tokens(llama_context * context, const std::vector<llama_token> & input) {
    auto position = llama_pos{0};
    while (static_cast<size_t>(position) < input.size()) {
        const auto count = std::min<size_t>(batch_tokens, input.size() - position);
        evaluate(context, input.data() + position, static_cast<uint32_t>(count), position,
                 position + count == input.size());
        position += static_cast<llama_pos>(count);
    }
    return position;
}

Sampler chat_sampler(const llama_vocab * vocab, bool thinking) {
    Sampler sampler(llama_sampler_chain_init(llama_sampler_chain_default_params()), llama_sampler_free);
    if (!thinking) {
        llama_sampler_chain_add(sampler.get(),
            llama_sampler_init_penalties(llama_vocab_n_tokens(vocab), max_output, 1.0f, 0.0f, 1.5f));
    }
    llama_sampler_chain_add(sampler.get(), llama_sampler_init_temp(thinking ? 1.0f : 0.7f));
    llama_sampler_chain_add(sampler.get(), llama_sampler_init_top_k(20));
    llama_sampler_chain_add(sampler.get(), llama_sampler_init_top_p(thinking ? 0.95f : 0.80f, 1));
    llama_sampler_chain_add(sampler.get(), llama_sampler_init_dist(LLAMA_DEFAULT_SEED));
    return sampler;
}

void generate(llama_context * context, const llama_vocab * vocab, uint32_t id,
              llama_pos position, uint32_t limit, const Sampler & sampler) {
    std::array<uint8_t, max_piece + 4> piece{};
    uint32_t emitted = 0;
    uint8_t reason = 1;
    while (emitted < limit) {
        const auto token = llama_sampler_sample(sampler.get(), context, -1);
        if (llama_vocab_is_eog(vocab, token)) {
            reason = 0;
            break;
        }
        const auto length = llama_token_to_piece(vocab, token,
            reinterpret_cast<char *>(piece.data() + 4), max_piece, 0, true);
        if (length < 0 || static_cast<size_t>(length) > max_piece) {
            throw std::runtime_error("oversized native token");
        }
        put_u32(piece.data(), static_cast<uint32_t>(token));
        emit(Event::Token, id, piece.data(), static_cast<uint32_t>(length) + 4);
        ++emitted;
        if (emitted < limit) {
            evaluate(context, &token, 1, position++, true);
        }
    }
    std::array<uint8_t, 5> terminal{reason};
    put_u32(terminal.data() + 1, emitted);
    emit(Event::Terminal, id, terminal.data(), terminal.size());
}

void serve(llama_context * context, const llama_vocab * vocab, mtmd_context * projector) {
    uint32_t previous = 0;
    uint8_t command;
    while (read_exact(&command, 1, true)) {
        std::array<uint8_t, 8> header{};
        if ((command != 1 && command != 2) || !read_exact(header.data(), header.size())) {
            throw std::runtime_error("invalid worker operation");
        }
        const auto id = read_u32(header.data());
        const auto value = read_u32(header.data() + 4);
        if (id <= previous) {
            throw std::runtime_error("invalid native admission");
        }
        previous = id;
        if (command == 2) {
            if (value == 0 || value > max_output) {
                throw std::runtime_error("invalid chat output allowance");
            }
            auto chat = admit_chat(projector, id, value);
            if (chat.chunks) {
                llama_memory_clear(llama_get_memory(context), true);
                emit(Event::Prefill, id);
                const auto position = evaluate_chat(projector, context, chat.chunks, batch_tokens);
                chat.chunks.reset();
                emit(Event::Prefilled, id);
                generate(context, vocab, id, position, value, chat_sampler(vocab, chat.thinking));
            }
            continue;
        }
        const auto count = value;
        std::array<uint8_t, 4> limit_bytes{};
        read_exact(limit_bytes.data(), limit_bytes.size());
        const auto limit = read_u32(limit_bytes.data());
        if (count == 0 || limit == 0 || limit > max_output || count > context_tokens - limit) {
            throw std::runtime_error("invalid native admission");
        }
        std::vector<uint8_t> bytes(static_cast<size_t>(count) * 4);
        read_exact(bytes.data(), bytes.size());
        std::vector<llama_token> tokens;
        tokens.reserve(count);
        for (uint32_t index = 0; index < count; ++index) {
            const auto token = read_u32(bytes.data() + 4 * index);
            if (token >= static_cast<uint32_t>(llama_vocab_n_tokens(vocab))) {
                throw std::runtime_error("token is outside the selected vocabulary");
            }
            tokens.push_back(static_cast<llama_token>(token));
        }
        llama_memory_clear(llama_get_memory(context), true);
        emit(Event::Prefill, id);
        const auto position = prefill_tokens(context, tokens);
        emit(Event::Prefilled, id);
        generate(context, vocab, id, position, limit, Sampler(llama_sampler_init_greedy(), llama_sampler_free));
    }
}

void ready() {
    std::array<uint8_t, 4> capacity{};
    put_u32(capacity.data(), context_tokens);
    emit(Event::Ready, 0, capacity.data(), capacity.size());
}

int count_output(const ModelFiles & files) {
    ggml_backend_dev_t cpu_only[]{nullptr};
    const auto model = load_model(files, cpu_only, true);
    if (!model) {
        return 1;
    }
    ready();
    std::array<uint8_t, 9> request{};
    read_exact(request.data(), request.size());
    const auto id = read_u32(request.data() + 1);
    const auto bytes = read_u32(request.data() + 5);
    if (request[0] != 4 || id != 1 || bytes == 0 || bytes > max_report_bytes) {
        return 1;
    }
    std::string text(bytes, '\0');
    read_exact(text.data(), text.size());
    const auto count = -static_cast<int64_t>(llama_tokenize(llama_model_get_vocab(model.get()),
        text.data(), static_cast<int32_t>(bytes), nullptr, 0, false, false));
    if (count <= 0 || count > bytes) {
        return 1;
    }
    std::array<uint8_t, 4> result{};
    put_u32(result.data(), static_cast<uint32_t>(count));
    emit(Event::Counted, id, result.data(), result.size());
    return 0;
}

} // namespace

int main(int argc, char ** argv) {
    try {
        if (argc == 2 && std::string_view(argv[1]) == "--protocol-version") {
            return std::printf("%u\n", static_cast<unsigned>(protocol_version)) > 0 ? 0 : 1;
        }
        const bool count_only = argc == 2 && std::string_view(argv[1]) == "--count-output";
        if (argc != 1 && !count_only) {
            return 1;
        }
        ModelFiles files;
        files.receive();
        std::thread(watch_host).detach();
        if (count_only) {
            return count_output(files);
        }
        llama_backend_init();
        auto * metal = ggml_backend_dev_by_name("MTL0");
        if (!metal) {
            return 1;
        }
        ggml_backend_dev_t devices[]{metal, nullptr};
        auto model = load_model(files, devices);
        if (!model) {
            return 1;
        }
        auto settings = llama_context_default_params();
        settings.n_ctx = context_tokens;
        settings.n_batch = batch_tokens;
        settings.n_ubatch = batch_tokens;
        settings.n_threads = 8;
        settings.n_threads_batch = 8;
        Context context(llama_init_from_model(model.get(), settings), llama_free);
        if (!context || llama_n_ctx(context.get()) != context_tokens) {
            return 1;
        }
        auto vision = mtmd_context_params_default();
        vision.device = metal;
        vision.use_gpu = true;
        vision.warmup = false;
        Projector projector(mtmd_init_from_file(files.path(3).c_str(), model.get(), vision), mtmd_free);
        if (!projector || !mtmd_support_vision(projector.get())) {
            return 1;
        }
        ready();
        serve(context.get(), llama_model_get_vocab(model.get()), projector.get());
        return 0;
    } catch (const std::exception &) {
        return 1;
    }
}
