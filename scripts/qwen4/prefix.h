#pragma once

#include "llama.h"
#include "mtmd.h"

#include <cstdint>
#include <string>
#include <vector>

namespace qw4 {

struct PromptImage {
    llama_pos position;
    llama_pos positions;
    size_t tokens;
    std::string id;

    bool operator==(const PromptImage & other) const;
};

class PromptPrefix {
public:
    explicit PromptPrefix(const mtmd_input_chunks * chunks);
    PromptPrefix() = default;

    llama_pos shared_with(const PromptPrefix & other) const;
    uint32_t token_count(llama_pos position) const;

private:
    std::vector<llama_token> positions_;
    std::vector<PromptImage> images_;
};

// Attention and indexer state stay in the context. Checkpoints hold the
// recurrent state needed to trim that context back to a verified boundary.
class PrefixCache {
public:
    llama_pos begin(llama_context * context, PromptPrefix prompt);
    void save(llama_context * context, llama_pos position, bool near_end);
    uint32_t token_count(llama_pos position) const;
    void reset();

private:
    struct Checkpoint {
        llama_pos position;
        std::vector<uint8_t> state;
    };
    PromptPrefix prompt_;
    std::vector<Checkpoint> checkpoints_;
};

} // namespace qw4
