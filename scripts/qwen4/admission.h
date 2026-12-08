#pragma once

#include "mtmd.h"

#include <cstdint>
#include <memory>

namespace qw4 {

using Chunks = std::unique_ptr<mtmd_input_chunks, decltype(&mtmd_input_chunks_free)>;

struct AdmittedChat {
    Chunks chunks{nullptr, mtmd_input_chunks_free};
    bool thinking = true;
};

// The returned chunks are the exact input for prefill. Empty chunks indicate rejection.
AdmittedChat admit_chat(mtmd_context * projector, uint32_t id, uint32_t output_limit);
llama_pos evaluate_chat(mtmd_context * projector, llama_context * context,
                        const Chunks & chunks, uint32_t batch_tokens);

} // namespace qw4
