#include "prompt.h"

#include "ggml-backend.h"
#include "gguf.h"

#include <algorithm>
#include <array>
#include <cmath>
#include <fstream>
#include <iostream>
#include <memory>
#include <stdexcept>
#include <string>
#include <vector>

namespace {

using qw4::Json;
using Model = std::unique_ptr<llama_model, decltype(&llama_model_free)>;
using Metadata = std::unique_ptr<gguf_context, decltype(&gguf_free)>;
using Tensors = std::unique_ptr<ggml_context, decltype(&ggml_free)>;

constexpr size_t context_tokens = 512;
constexpr int embedding_width = 8;
constexpr int ffn_width = 16;
constexpr int tensor_count = 11;

Metadata read_metadata(const char * path) {
    Metadata metadata(gguf_init_from_file(path, {true, nullptr}), gguf_free);
    if (!metadata) {
        throw std::runtime_error("cannot read probe GGUF metadata");
    }
    return metadata;
}

void add_tensor(gguf_context * file, ggml_context * buffer, const char * name,
                int64_t columns, int64_t rows = 1) {
    auto * tensor = rows == 1
        ? ggml_new_tensor_1d(buffer, GGML_TYPE_F32, columns)
        : ggml_new_tensor_2d(buffer, GGML_TYPE_F32, columns, rows);
    ggml_set_name(tensor, name);
    auto * data = ggml_get_data_f32(tensor);
    // Small non-zero synthetic values give the prefill a real native graph to run.
    std::fill(data, data + ggml_nelements(tensor), 0.125f);
    gguf_add_tensor(file, tensor);
}

void make_fixture(const char * vocabulary_file, const char * const * output_paths) {
    auto source = read_metadata(vocabulary_file);
    const auto vocab_size = gguf_get_arr_n(source.get(), gguf_find_key(source.get(), "tokenizer.ggml.tokens"));
    Tensors buffer(ggml_init({16 * 1024 * 1024, nullptr, false}), ggml_free);
    if (!buffer || vocab_size != 248320) {
        throw std::runtime_error("unexpected vocabulary or fixture allocation");
    }
    for (uint16_t index = 0; index < 3; ++index) {
        Metadata file(gguf_init_empty(), gguf_free);
        if (index == 0) {
            gguf_set_kv(file.get(), source.get());
            for (int64_t key = gguf_get_n_kv(file.get()) - 1; key >= 0; --key) {
                const std::string name = gguf_get_key(file.get(), key);
                if (name.rfind("tokenizer.", 0) != 0) {
                    gguf_remove_key(file.get(), name.c_str());
                }
            }
            gguf_set_val_str(file.get(), "general.architecture", "llama");
            gguf_set_val_str(file.get(), "general.name", "Synthetic fixture using Qwen4 vocabulary");
            gguf_set_val_u32(file.get(), "llama.block_count", 1);
            gguf_set_val_u32(file.get(), "llama.context_length", context_tokens);
            gguf_set_val_u32(file.get(), "llama.embedding_length", embedding_width);
            gguf_set_val_u32(file.get(), "llama.feed_forward_length", ffn_width);
            gguf_set_val_u32(file.get(), "llama.attention.head_count", 1);
            gguf_set_val_f32(file.get(), "llama.attention.layer_norm_rms_epsilon", 1e-5f);
        } else if (index == 1) {
            add_tensor(file.get(), buffer.get(), "token_embd.weight", embedding_width, vocab_size);
            add_tensor(file.get(), buffer.get(), "blk.0.attn_norm.weight", embedding_width);
            add_tensor(file.get(), buffer.get(), "blk.0.attn_q.weight", embedding_width, embedding_width);
            add_tensor(file.get(), buffer.get(), "blk.0.attn_k.weight", embedding_width, embedding_width);
            add_tensor(file.get(), buffer.get(), "blk.0.attn_v.weight", embedding_width, embedding_width);
            add_tensor(file.get(), buffer.get(), "blk.0.attn_output.weight", embedding_width, embedding_width);
            add_tensor(file.get(), buffer.get(), "blk.0.ffn_norm.weight", embedding_width);
            add_tensor(file.get(), buffer.get(), "blk.0.ffn_gate.weight", embedding_width, ffn_width);
            add_tensor(file.get(), buffer.get(), "blk.0.ffn_down.weight", ffn_width, embedding_width);
            add_tensor(file.get(), buffer.get(), "blk.0.ffn_up.weight", embedding_width, ffn_width);
        } else {
            add_tensor(file.get(), buffer.get(), "output_norm.weight", embedding_width);
        }
        gguf_set_val_u16(file.get(), "split.no", index);
        gguf_set_val_u16(file.get(), "split.count", 3);
        gguf_set_val_i32(file.get(), "split.tensors.count", tensor_count);
        if (!gguf_write_to_file(file.get(), output_paths[index], false)) {
            throw std::runtime_error("cannot write synthetic GGUF");
        }
    }
}

Json read_requests(const char * path) {
    std::ifstream input(path, std::ios::binary);
    if (!input) {
        throw std::runtime_error("cannot open fixture requests");
    }
    return Json::parse(input);
}

Json run_fixtures(const llama_model * model, const Json & requests, llama_context * context) {
    Json results = Json::object();
    for (const auto & entry : requests.items()) {
        const auto * vocab = llama_model_get_vocab(model);
        auto parts = qw4::render_prompt(entry.value());
        Json images = Json::array();
        for (auto & part : parts) {
            if (part.kind == qw4::PromptPartKind::image) {
                if (context) {
                    throw std::runtime_error("image placeholders are for encoding comparison only");
                }
                images.push_back(part.image_index);
                part = {qw4::PromptPartKind::protocol, "<|vision_start|><|image_pad|><|vision_end|>"};
            }
        }
        auto prompt = qw4::tokenize_prompt_parts(vocab, parts, context_tokens);
        if (prompt.tokens.empty()) {
            throw std::runtime_error("empty fixture prompt");
        }
        const size_t admitted = prompt.tokens.size();
        if (qw4::tokenize_prompt_parts(vocab, parts, admitted).tokens != prompt.tokens) {
            throw std::logic_error("exact-limit fixture changed its token IDs");
        }
        try {
            qw4::tokenize_prompt_parts(vocab, parts, admitted - 1);
            throw std::logic_error("over-budget fixture unexpectedly admitted");
        } catch (const std::length_error &) {
            // One token less than the exact observed count must fail admission.
        }

        Json & result = results[entry.key()];
        result["rendered"] = prompt.rendered;
        result["image_order"] = images;
        result["ids"] = prompt.tokens;
        result["admitted"] = admitted;
        if (context) {
            llama_memory_clear(llama_get_memory(context), true);
            std::unique_ptr<llama_batch_ext, decltype(&llama_batch_ext_free)> batch(
                llama_batch_ext_init(context), llama_batch_ext_free);
            // Submit only the admitted IDs, without rendering or tokenising again.
            std::vector<llama_token> submitted;
            for (const auto token : prompt.tokens) {
                const auto index = llama_batch_ext_add_token(batch.get(), 0, token);
                const auto position = static_cast<llama_pos>(submitted.size());
                if (index != position || !llama_batch_ext_set_pos(batch.get(), index, &position)) {
                    throw std::runtime_error("cannot prepare synthetic prefill batch");
                }
                submitted.push_back(token);
            }
            if (!llama_batch_ext_set_output_logits(batch.get(), static_cast<int32_t>(admitted - 1), true) ||
                    llama_process(context, LLAMA_PROCESS_TYPE_DECODE, batch.get()) != 0) {
                throw std::runtime_error("synthetic model failed native prefill");
            }
            result["prefill_ids"] = std::move(submitted);
            const auto * logits = llama_get_logits_ith(context, -1);
            if (!logits || !std::isfinite(logits[0])) {
                throw std::runtime_error("synthetic prefill produced no finite logits");
            }
        }
    }
    return results;
}

} // namespace

int main(int argc, char ** argv) {
    try {
        if (argc < 2) {
            throw std::runtime_error("expected make, encode, strict or legacy");
        }
        const std::string mode = argv[1];
        if (mode == "make" && argc == 6) {
            make_fixture(argv[2], argv + 3);
            return 0;
        }
        llama_backend_init();
        auto params = llama_model_default_params();
        if (mode == "encode" && argc == 4) {
            auto metadata = read_metadata(argv[2]);
            params.vocab_only = true;
            Model model(llama_model_init_from_user(metadata.get(), nullptr, nullptr, params), llama_model_free);
            if (!model) {
                throw std::runtime_error("cannot load vocabulary");
            }
            std::cout << run_fixtures(model.get(), read_requests(argv[3]), nullptr).dump(2) << '\n';
            return 0;
        }
        if ((mode == "strict" || mode == "legacy") && argc >= 4) {
            ggml_backend_load_all();
            // Keep the audited fixture on CPU. GPU execution is a separate run.
            ggml_backend_dev_t cpu_only[] = {nullptr};
            params.strict_splits = mode == "strict";
            params.devices = cpu_only;
            params.n_gpu_layers = 0;
            params.load_mode = LLAMA_LOAD_MODE_MMAP;
            std::vector<const char *> paths(argv + 3, argv + argc);
            Model model(llama_model_load_from_splits(paths.data(), paths.size(), params), llama_model_free);
            if (!model) {
                return 1;
            }
            auto context_params = llama_context_default_params();
            context_params.n_ctx = context_tokens;
            context_params.n_batch = context_tokens;
            context_params.n_ubatch = context_tokens;
            context_params.n_threads = 2;
            context_params.n_threads_batch = 2;
            context_params.offload_kqv = false;
            context_params.op_offload = false;
            std::unique_ptr<llama_context, decltype(&llama_free)> context(
                llama_init_from_model(model.get(), context_params), llama_free);
            if (!context) {
                throw std::runtime_error("cannot create fixture context");
            }
            std::cout << run_fixtures(model.get(), read_requests(argv[2]), context.get()).dump(2) << '\n';
            return 0;
        }
        throw std::runtime_error("invalid probe arguments");
    } catch (const std::exception & error) {
        std::cerr << error.what() << '\n';
        return 2;
    }
}
