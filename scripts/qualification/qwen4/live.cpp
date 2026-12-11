#include "prompt.h"

#include "ggml-backend.h"
#include "mtmd.h"
#include "mtmd-helper.h"

#include <array>
#include <chrono>
#include <cstdint>
#include <iostream>
#include <libproc.h>
#include <memory>
#include <stdexcept>
#include <string>
#include <sys/resource.h>
#include <unistd.h>
#include <vector>

namespace {

using qw4::Json;
using Clock = std::chrono::steady_clock;
using Model = std::unique_ptr<llama_model, decltype(&llama_model_free)>;
using Context = std::unique_ptr<llama_context, decltype(&llama_free)>;
using Batch = std::unique_ptr<llama_batch_ext, decltype(&llama_batch_ext_free)>;
using Projector = std::unique_ptr<mtmd_context, decltype(&mtmd_free)>;
using Bitmap = std::unique_ptr<mtmd_bitmap, decltype(&mtmd_bitmap_free)>;
using Chunks = std::unique_ptr<mtmd_input_chunks, decltype(&mtmd_input_chunks_free)>;

constexpr int threads = 8;
constexpr int batch_size = 256;
constexpr int max_output = 64;

double elapsed_ms(Clock::time_point start) {
    return std::chrono::duration<double, std::milli>(Clock::now() - start).count();
}

Json resource_sample() {
    struct rusage_info_v4 usage{};
    if (proc_pid_rusage(getpid(), RUSAGE_INFO_V4, reinterpret_cast<rusage_info_t *>(&usage)) != 0) {
        throw std::runtime_error("cannot read native process resource counters");
    }
    return {
        {"footprint_bytes", usage.ri_phys_footprint},
        {"peak_footprint_bytes", usage.ri_lifetime_max_phys_footprint},
        {"rss_bytes", usage.ri_resident_size},
        {"disk_read_bytes", usage.ri_diskio_bytesread},
        {"pageins", usage.ri_pageins},
    };
}

void emit(Json row) {
    std::cout << row.dump() << std::endl;
}

std::string hex_piece(const llama_vocab * vocab, llama_token token) {
    std::array<char, 1024> buf{};
    const int count = llama_token_to_piece(vocab, token, buf.data(), buf.size(), 0, false);
    if (count < 0) {
        throw std::runtime_error("token piece exceeds fixture buffer");
    }
    std::string hex;
    constexpr char digits[] = "0123456789abcdef";
    for (int index = 0; index < count; ++index) {
        const auto byte = static_cast<unsigned char>(buf[index]);
        hex += digits[byte >> 4];
        hex += digits[byte & 15];
    }
    return hex;
}

Bitmap make_swatch(std::array<unsigned char, 3> colour) {
    constexpr size_t side = 384;
    std::vector<unsigned char> rgb;
    rgb.reserve(side * side * 3);
    for (size_t pixel = 0; pixel < side * side; ++pixel) {
        rgb.insert(rgb.end(), colour.begin(), colour.end());
    }
    return Bitmap(mtmd_bitmap_init(side, side, rgb.data()), mtmd_bitmap_free);
}

Chunks prepare_chunks(mtmd_context * projector, const Json & request, const mtmd_bitmap * bitmap) {
    const auto prompt = qw4::render_prompt(request);
    std::vector<mtmd_input_text> text(prompt.size());
    std::vector<mtmd_input_part> parts(prompt.size());
    std::vector<const mtmd_input_part *> ordered;
    size_t images = 0;
    for (size_t i = 0; i < prompt.size(); ++i) {
        const auto & part = prompt[i];
        if (part.kind == qw4::PromptPartKind::image) {
            if (!bitmap || ++images != 1) {
                throw std::runtime_error("unexpected image position in fixture");
            }
            parts[i] = {nullptr, bitmap};
        } else {
            text[i] = {part.text.data(), part.text.size(), false,
                       part.kind == qw4::PromptPartKind::protocol};
            parts[i] = {&text[i], nullptr};
        }
        ordered.push_back(&parts[i]);
    }
    if (bitmap && images != 1) {
        throw std::runtime_error("fixture bitmap has no image part");
    }
    Chunks chunks(mtmd_input_chunks_init(), mtmd_input_chunks_free);
    if (!chunks || mtmd_tokenize_from_parts(projector, chunks.get(), ordered.data(), ordered.size(), false) != 0) {
        throw std::runtime_error("native typed prompt preparation failed");
    }
    return chunks;
}

Json describe_chunks(const mtmd_input_chunks * chunks, std::vector<llama_token> & text) {
    Json ordered = Json::array();
    for (size_t index = 0; index < mtmd_input_chunks_size(chunks); ++index) {
        const auto * chunk = mtmd_input_chunks_get(chunks, index);
        const auto count = mtmd_input_chunk_get_n_tokens(chunk);
        const auto positions = mtmd_input_chunk_get_n_pos(chunk);
        if (mtmd_input_chunk_get_type(chunk) == MTMD_INPUT_CHUNK_TYPE_TEXT) {
            size_t text_tokens = 0;
            const auto * ids = mtmd_input_chunk_get_tokens_text(chunk, &text_tokens);
            if (text_tokens != count) {
                throw std::runtime_error("native text chunk count differs from its token IDs");
            }
            const std::vector<llama_token> ids_owned(ids, ids + count);
            text.insert(text.end(), ids_owned.begin(), ids_owned.end());
            ordered.push_back({{"kind", "text"}, {"positions", positions}, {"ids", ids_owned}});
        } else if (mtmd_input_chunk_get_type(chunk) == MTMD_INPUT_CHUNK_TYPE_IMAGE) {
            ordered.push_back({{"kind", "image"}, {"positions", positions}, {"tokens", count}});
        } else {
            throw std::runtime_error("unexpected native chunk kind");
        }
    }
    return ordered;
}

Json request_for(const std::string & name) {
    std::string text = "Reply in one sentence: what causes the phases of the Moon?";
    Json content = text;
    if (name == "red" || name == "blue") {
        content = Json::array({{{"type", "image"}}, {{"type", "text"},
            {"text", "Which colour fills this image? Answer with one English colour word."}}});
    }
    if (name == "silent") {
        // A real, longer prefill gives the supervisor a cancellable interval.
        for (int i = 0; i < 600; ++i) {
            text += " Observe the illuminated part as the Moon moves.";
        }
        content = text;
    }
    return {
        {"reasoning_effort", name == "reasoning" ? "low" : "off"},
        {"messages", Json::array({{{"role", "user"}, {"content", content}}})},
    };
}

void decode_next(llama_context * context, llama_token token, llama_pos pos) {
    Batch batch(llama_batch_ext_init(context), llama_batch_ext_free);
    const auto index = llama_batch_ext_add_token(batch.get(), 0, token);
    if (index != 0 || !llama_batch_ext_set_pos(batch.get(), index, &pos) ||
            !llama_batch_ext_set_output_logits(batch.get(), index, true) ||
            llama_process(context, LLAMA_PROCESS_TYPE_DECODE, batch.get()) != 0) {
        throw std::runtime_error("live next-token decode failed");
    }
}

void run_request(const std::string & name, llama_model * model, llama_context * context,
                 mtmd_context * projector) {
    const bool silent = name == "silent";
    const auto start = Clock::now();
    const auto * vocab = llama_model_get_vocab(model);
    llama_memory_clear(llama_get_memory(context), true);
    Bitmap bitmap(nullptr, mtmd_bitmap_free);
    if (name == "red") {
        bitmap = make_swatch({255, 0, 0});
    } else if (name == "blue") {
        bitmap = make_swatch({0, 0, 255});
    }
    auto request = request_for(name);
    auto chunks = prepare_chunks(projector, request, bitmap.get());
    const size_t tokens = mtmd_helper_get_n_tokens(chunks.get());
    if (tokens + max_output > llama_n_ctx(context)) {
        throw std::runtime_error("live prompt exceeds configured context");
    }
    std::vector<llama_token> text;
    const Json chunk_summary = describe_chunks(chunks.get(), text);
    if (!bitmap && qw4::prepare_prompt(vocab, request, llama_n_ctx(context)).tokens != text) {
        throw std::runtime_error("multimodal path retokenised the admitted text differently");
    }
    if (!silent) {
        emit({{"type", "admitted"}, {"request", name}, {"tokens", tokens},
              {"chunks", chunk_summary}, {"ms", elapsed_ms(start)}, {"resource", resource_sample()}});
    }
    llama_pos next_position = 0;
    if (silent) {
        std::cerr << "QW4_SILENT_PREFILL_ENTERED" << std::endl;
    }
    const auto prefill = Clock::now();
    if (mtmd_helper_eval_chunks(projector, context, chunks.get(), 0, 0, batch_size, true, &next_position) != 0 ||
            next_position != mtmd_helper_get_n_pos(chunks.get())) {
        throw std::runtime_error("live prefill failed or consumed a different position count");
    }
    if (silent) {
        throw std::runtime_error("silent prefill finished before cancellation");
    }

    emit({{"type", "prefill"}, {"request", name}, {"ms", elapsed_ms(prefill)},
          {"resource", resource_sample()}});
    const auto decode_begin = Clock::now();
    std::unique_ptr<llama_sampler, decltype(&llama_sampler_free)> sampler(
        llama_sampler_init_greedy(), llama_sampler_free);
    const auto end_thought = qw4::prepare_prompt(vocab, {{"messages", Json::array()},
        {"reasoning_effort", "off"}}, llama_n_ctx(context)).tokens.back();
    bool thinking = name == "reasoning";
    int emitted = 0;
    const int limit = bitmap ? 20 : max_output;
    std::string finish = "length";
    while (emitted < limit) {
        const auto token = llama_sampler_sample(sampler.get(), context, -1);
        if (llama_vocab_is_eog(vocab, token)) {
            finish = "stop";
            break;
        }
        if (thinking && token == end_thought) {
            thinking = false;
        } else {
            emit({{"type", "token"}, {"request", name}, {"channel", thinking ? "reasoning" : "content"},
                  {"id", token}, {"hex", hex_piece(vocab, token)}, {"ms", elapsed_ms(start)}});
        }
        ++emitted;
        if (emitted < limit) {
            decode_next(context, token, next_position++);
        }
    }
    emit({{"type", "terminal"}, {"request", name}, {"finish", finish}, {"tokens", emitted},
          {"decode_ms", elapsed_ms(decode_begin)}, {"resource", resource_sample()}});
}

int context_arg(const char * value) {
    const int n_ctx = std::stoi(value);
    if (n_ctx < 4096 || n_ctx > 32768) {
        throw std::runtime_error("qualification context must be between 4096 and 32768");
    }
    return n_ctx;
}

} // namespace

extern "C" int qw4_live_entry(int argc, char ** argv) {
    try {
        if (argc != 6) {
            throw std::runtime_error("expected context, projector, and three ordered shard paths");
        }
        const auto start = Clock::now();
        const int n_ctx = context_arg(argv[1]);
        llama_backend_init();
        ggml_backend_load_all();
        auto * metal = ggml_backend_dev_by_name("MTL0");
        if (!metal) {
            throw std::runtime_error("Metal backend unavailable");
        }
        const auto baseline = resource_sample();
        ggml_backend_dev_t devices[] = {metal, nullptr};
        auto model_params = llama_model_default_params();
        model_params.devices = devices;
        model_params.n_gpu_layers = -1;
        model_params.strict_splits = true;
        model_params.load_mode = LLAMA_LOAD_MODE_MMAP;
        model_params.lazy_mode = LLAMA_LAZY_MODE_AUTO;
        const char * paths[] = {argv[3], argv[4], argv[5]};
        Model model(llama_model_load_from_splits(paths, 3, model_params), llama_model_free);
        if (!model) {
            return 1;
        }
        const auto load_ms = elapsed_ms(start);

        auto config = llama_context_default_params();
        config.n_ctx = n_ctx;
        config.n_batch = batch_size;
        config.n_ubatch = batch_size;
        config.n_threads = threads;
        config.n_threads_batch = threads;
        Context context(llama_init_from_model(model.get(), config), llama_free);
        auto vision_config = mtmd_context_params_default();
        vision_config.use_gpu = true;
        vision_config.device = metal;
        vision_config.warmup = false;
        vision_config.n_threads = threads;
        vision_config.print_timings = true;
        Projector projector(mtmd_init_from_file(argv[2], model.get(), vision_config), mtmd_free);
        if (!context || !projector || !mtmd_support_vision(projector.get())) {
            throw std::runtime_error("live context or vision projector unavailable");
        }

        emit({{"type", "ready"}, {"load_ms", load_ms}, {"ready_ms", elapsed_ms(start)},
              {"context", llama_n_ctx(context.get())}, {"baseline", baseline}, {"resource", resource_sample()}});
        for (std::string name; std::getline(std::cin, name);) {
            if (name != "text" && name != "red" && name != "blue" &&
                    name != "reasoning" && name != "silent") {
                throw std::runtime_error("unknown live fixture");
            }
            run_request(name, model.get(), context.get(), projector.get());
        }
        return 0;
    } catch (const std::exception & error) {
        std::cerr << "QW4_FAILURE " << error.what() << '\n';
        return 2;
    }
}

#ifndef QW4_EMBEDDED
int main(int argc, char ** argv) {
    return qw4_live_entry(argc, argv);
}
#endif
