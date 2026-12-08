#pragma once

#include "llama.h"

#include <nlohmann/json.hpp>
#include <string>
#include <vector>

namespace qw4 {

using Json = nlohmann::ordered_json;

enum class PromptPartKind { protocol, data, image };

struct PromptPart {
    PromptPartKind kind;
    std::string text;
    size_t image_index = 0;
};

struct PreparedPrompt {
    std::vector<llama_token> tokens;
    std::string rendered;
};

std::vector<PromptPart> render_prompt(const Json & request);
PreparedPrompt prepare_prompt(const llama_vocab * vocab, const Json & request, size_t context_tokens);
PreparedPrompt tokenize_prompt_parts(const llama_vocab * vocab, const std::vector<PromptPart> & parts,
                                      size_t context_tokens);

} // namespace qw4
